//! Deterministic checks over the production namei walk and a writable BreenFS.
use crate::fs::attrs::{Kgid, Kuid};
use crate::{
    attrs::{InodeAttrs, MountFlags},
    block::cache::BufferCache,
    breenfs::vfs::BreenFs,
    errno::Errno,
    fs::native_namei::{resolve_attrs_from, resolve_create_from, resolve_entry_from, resolve_from, resolve_rename_from, Resolved, Target, WorkingDir},
    model::image,
    permissions::Credentials,
    read_conformance::{Disk, NoWait},
    statfs_support::{mount, HeldMounts, TEST_MOUNTS},
    syscall_errno::{EACCES, EBUSY, EEXIST, ENOENT, EROFS},
    vfs::{
        FileSystem, NewNode, NodeAttrs, Remove, RenameMode, SetAttr, Timestamp, WriteAt, WriteReq,
    },
};
use std::sync::{Arc, Mutex};

struct Mount {
    id: usize,
    fs: Arc<BreenFs<NoWait>>,
    root: u64,
    disk: Arc<Disk>,
}

impl Mount {
    fn new(path: &[u8], cover: Option<(usize, u64)>, parent: Option<(usize, u64)>) -> Self {
        let id = mount::allocate_id().unwrap();
        Self::from_image(id, image(), path, cover, parent)
    }

    fn from_image(id: usize, bytes: Vec<u8>, path: &[u8], cover: Option<(usize, u64)>, parent: Option<(usize, u64)>) -> Self {
        let disk = Arc::new(Disk {
            bytes: Mutex::new(bytes),
            writable: true,
        });
        let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(NoWait)), id, 1).unwrap();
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
        ).unwrap())
        .unwrap();
        Self { id, fs, root, disk }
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

    fn bind(&self, path: &[u8], ino: u64, cover: u64, parent: u64, flags: MountFlags) -> Self {
        let id = mount::allocate_id().unwrap();
        let mut entry = mount::MountPoint::new(
            id, path.to_vec(), "breenfs", flags, mount::Backend::Fs(self.fs.clone()),
            ino, Some((self.id, cover)), Some((self.id, parent)),
        ).unwrap();
        entry.bind = Some((self.id, ino));
        entry.custody = Some(self.fs.open(ino).unwrap());
        mount::register(entry).unwrap();
        Self { id, fs: self.fs.clone(), root: ino, disk: self.disk.clone() }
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
        // A pin left on a removed directory, the cache's own included, would
        // still answer for it.
        if directory {
            assert_eq!(self.fs.getattr(victim), Err(Errno(ENOENT)), "a pin outlived the directory's removal");
        }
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

    fn assert_entry(&self, dir: u64, name: &[u8]) -> Option<NodeAttrs> {
        let parent = self.fs.open(dir).unwrap();
        let expected = match self.fs.lookup_open(&parent, name) {
            Ok(node) => Some(self.fs.read_attrs(node.ino).unwrap()),
            Err(Errno(ENOENT)) => None,
            Err(error) => panic!("full lookup of {name:?} failed: {error:?}"),
        };
        assert_eq!(terminal_attrs(&parent, name).unwrap(), expected, "{name:?}");
        expected
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        mount::unmount(self.id, true).unwrap();
    }
}

fn fixture() -> (HeldMounts, Mount) {
    let registry = TEST_MOUNTS.lock();
    let root = Mount::new(b"/", None, None);
    (registry, root)
}

/// A directory of a virtual filesystem that no mount shows.
fn in_virtual(path: &str) -> WorkingDir {
    WorkingDir::Virtual { mount: None, path: path.into() }
}

#[test]
fn fd_links_retain_identity_and_propagate_inspection_failure() {
    let (_registry, _root) = fixture();
    let cred = Credentials::kernel();
    let walk = |name: &[u8], follow| {
        resolve_from(name, follow, Some(in_virtual("/proc/1/fd")), &cred)
    };
    assert_eq!(walk(b"3", true).unwrap().held.unwrap().0, 73);
    assert!(walk(b"3", false).unwrap().held.is_none());
    assert_eq!(walk(b"4", true).unwrap_err(), 13);
}

#[test]
fn fd_directory_walk_uses_held_node() {
    use crate::fs::procfs::HELD_NODE;
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"dir");
    let child = root.file(dir, b"child");
    *HELD_NODE.lock().unwrap() = Some(root.fs.open(dir).unwrap());
    let walk = |path: &[u8]| resolve_from(path, true,
        Some(in_virtual("/proc/1/fd")), &Credentials::kernel());
    let nested = walk(b"5/child");
    let slash = walk(b"5/");
    HELD_NODE.lock().unwrap().take();
    assert_eq!(nested.unwrap().handle().unwrap().ino, child);
    assert_eq!(slash.unwrap().handle().unwrap().ino, dir);
}

#[test]
fn fd_follow_exposes_native_target_and_pin() {
    use crate::fs::procfs::HELD_NODE;
    let (_registry, root) = fixture();
    let ino = root.file(root.root, b"file");
    *HELD_NODE.lock().unwrap() = Some(root.fs.open(ino).unwrap());
    let result = resolve_from(b"5", true,
        Some(in_virtual("/proc/1/fd")), &Credentials::kernel());
    HELD_NODE.lock().unwrap().take();
    let resolved = result.unwrap();
    assert!(matches!(resolved.target, Target::Inode { ino: n, .. } if n == ino));
    assert_eq!(resolved.handle().unwrap().ino, ino);
    assert_eq!(resolved.terminal_attrs.unwrap().1.ino, ino);
    assert!(resolved.held.is_some());
}

#[test]
fn virtual_dirfd_walks_children_without_native_inodes() {
    use crate::open_directory::{self, DirectoryOpen, O_NOFOLLOW};
    let (_registry, _root) = fixture();
    let cred = Credentials::kernel();
    for (base, child, expected) in [("/proc", "1", "/proc/1"), ("/dev", "pts", "/dev/pts")] {
        let start = in_virtual(base);
        let result = open_directory::resolve(child.as_bytes(), O_NOFOLLOW, Some(start), &cred,
            crate::vfs::path_cache::topology());
        assert!(matches!(result, Ok(DirectoryOpen::Walked(node))
            if node.virtual_path() == Some(expected) && !node.virtual_absent));
    }
    let start = in_virtual("/proc/1");
    let status = resolve_attrs_from(b"status", false, Some(start), &cred).unwrap();
    assert_eq!(status.virtual_path(), Some("/proc/1/status"));
    assert!(!status.virtual_absent);
}

/// `unlinkat(dirfd, name, 0)` from a held directory: one unlink in `held`
/// through the production walk and BreenFS's own unlink.
fn unlink_held(root: &Mount, held: &Arc<crate::vfs::VNode>, name: &[u8], cred: &Credentials) -> Result<Option<Resolved<Vec<u8>>>, u64> {
    use crate::fs::native_namei::{unlink_from, Mount as MountId};
    let start = WorkingDir::Fs { mount: MountId(root.id), dir: held.clone() };
    unlink_from(name, Some(start), cred, &|parent, name| {
        parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
    })
}

/// DEV-314(3): a held directory's unlink costs the same at any depth. The
/// walk used to name each ancestor by opening its parent and reading its
/// entries, four mount passes or more per level before the edit.
#[test]
fn held_directory_unlink_does_not_walk_the_ancestry() {
    let (_registry, root) = fixture();
    let cred = Credentials::kernel();
    let mut dir = root.root;
    for level in 0..8 {
        for sibling in 0..16 {
            root.file(dir, format!("sibling-{level}-{sibling:02}").as_bytes());
        }
        dir = root.dir(dir, format!("level-{level}").as_bytes());
    }
    let first = root.file(dir, b"first");
    root.file(dir, b"second");
    let held = root.fs.open(dir).unwrap();
    assert!(matches!(unlink_held(&root, &held, b"first", &cred), Ok(None)));
    assert_eq!(root.assert_entry(dir, b"first"), None);
    assert_eq!(root.fs.getattr(first).map(|attrs| attrs.nlink), Err(Errno(ENOENT)));

    let before = root.passes();
    assert!(matches!(unlink_held(&root, &held, b"second", &cred), Ok(None)));
    let passes = root.passes() - before;
    assert!(passes <= 2, "an unlink eight levels down took {passes} mount passes");
    assert_eq!(root.assert_entry(dir, b"second"), None);
    // Names that are not one ordinary component keep the full walk.
    assert!(matches!(unlink_held(&root, &held, b".", &cred), Ok(Some(_))));
    assert!(matches!(unlink_held(&root, &held, b"absent", &cred), Err(e) if e == ENOENT as u64));
}

/// newfstatat(2) of one name in the working directory costs the same at any
/// depth, and agrees with the full walk on what a mount, a link, a mode, and a
/// removal make of the name.
#[test]
fn held_directory_stat_names_no_ancestor_and_answers_as_the_walk_does() {
    use crate::fs::native_namei::{cached_stat_from, Mount as MountId};
    let (_registry, root) = fixture();
    let mut dir = root.root;
    for level in 0..8 {
        dir = root.dir(dir, format!("level-{level}").as_bytes());
    }
    let file = root.file(dir, b"file");
    let child = root.dir(dir, b"child");
    let link = root.fs.create(dir, b"link", NewNode::Symlink {
        attrs: InodeAttrs::new(0o777, 0, 0), target: b"file",
    }).unwrap();
    let start = WorkingDir::Fs { mount: MountId(root.id), dir: root.fs.open(dir).unwrap() };
    let user = Credentials::user(2000, 0);
    let held = |name: &[u8], follow| cached_stat_from(name, follow, Some(&start), &user, &mut core::mem::MaybeUninit::uninit()).map(|(device, attrs)| {
        assert_eq!(device, root.id);
        attrs.ino
    });
    let walked = |name: &[u8], follow| resolve_attrs_from(name, follow, Some(start.clone()), &user)
        .map(|resolved| match resolved.target {
            Target::Inode { ino, .. } => Some(ino),
            _ => None,
        });

    assert_eq!(held(b"file", true), Some(file));
    for (name, follow, ino) in [(&b"file"[..], true, file), (b"child", false, child), (b"link", false, link)] {
        assert_eq!(held(name, follow), Some(ino));
        assert_eq!(walked(name, follow), Ok(Some(ino)));
    }
    let before = root.passes();
    let (_, acquisitions) = mount::acquisition_test::count(|| held(b"file", true));
    assert_eq!(acquisitions, 1, "a held name's stat named its ancestors");
    assert_eq!(root.passes(), before, "a warm held name's stat entered BreenFS");

    // What one lookup cannot answer goes to the walk.
    for (name, follow) in [(&b"link"[..], true), (b"absent", false), (b".", false), (b"..", false), (b"child/", false)] {
        assert_eq!(held(name, follow), None, "{name:?}");
    }
    let source = root.dir(root.root, b"source");
    {
        let _cover = root.bind(b"/cover", source, child, dir, MountFlags::default());
        assert_eq!(held(b"child", false), None);
        assert_eq!(walked(b"child", false), Ok(Some(source)));
    }
    root.fs.setattr(dir, SetAttr { mode: Some(0o744), ..SetAttr::default() }).unwrap();
    assert_eq!(held(b"file", true), None);
    assert_eq!(walked(b"file", true), Err(EACCES as u64));
    root.fs.setattr(dir, SetAttr { mode: Some(0o755), ..SetAttr::default() }).unwrap();
    root.remove(dir, b"file", file, false);
    assert_eq!(held(b"file", true), None);
}

/// A directory's remembered name is only a hint: a rename, another directory
/// under the old name, and a move to another parent are each seen at once.
/// With a hint that holds, naming it reads no directory.
#[test]
fn a_directory_is_named_as_it_is_now_not_as_it_was() {
    let (_registry, root) = fixture();
    let parent = root.dir(root.root, b"parent");
    for sibling in 0..200 {
        root.dir(parent, format!("sibling-{sibling}").as_bytes());
    }
    let dir = root.dir(parent, b"before");
    let node = root.fs.open(dir).unwrap();
    let name = || crate::vfs::names::parent_name(&node).map(|(parent, name)| (parent.ino, name)).unwrap();
    let rename = |from, old: &[u8], to, new: &[u8]| {
        root.fs.rename(from, old, to, new, RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    };
    // The first naming searches the parent, and the second looks the name up.
    for _ in 0..2 {
        assert_eq!(name(), (parent, b"before".to_vec()));
    }
    let before = root.passes();
    assert_eq!(name(), (parent, b"before".to_vec()));
    let passes = root.passes() - before;
    assert!(passes <= 2, "a name that still holds took {passes} mount passes");

    rename(parent, b"before", parent, b"after");
    assert_eq!(name(), (parent, b"after".to_vec()));
    root.dir(parent, b"before");
    rename(parent, b"after", parent, b"again");
    rename(parent, b"before", parent, b"after");
    assert_eq!(name(), (parent, b"again".to_vec()));
    rename(parent, b"again", root.root, b"again");
    root.dir(parent, b"again");
    assert_eq!(name(), (root.root, b"again".to_vec()));
}

/// A listing gives the dots and the entries in one pass, and remembers the end
/// that it came to until the directory changes. A listing that its caller
/// stopped, or that starts elsewhere, is at no end.
#[test]
fn a_listing_remembers_its_end_until_the_directory_changes() {
    use crate::vfs::file::OpenFile;
    let (_registry, root) = fixture();
    let above = root.dir(root.root, b"above");
    let dir = root.dir(above, b"dir");
    let file = root.file(dir, b"first");
    let open = OpenFile::new(root.fs.clone(), root.fs.open(dir).unwrap());
    let list = |pos, ended, room: usize| {
        let mut entries = Vec::new();
        let listed = open.dirent_names(pos, ended, &mut |entry, _| {
            let more = entries.len() < room;
            if more { entries.push((entry.ino, entry.name.to_vec())); }
            Ok(more)
        }).unwrap();
        (entries, listed)
    };
    let before = root.passes();
    let (entries, listed) = list(0, None, 9);
    assert_eq!(root.passes() - before, 1);
    assert_eq!(entries, [(dir, b".".to_vec()), (above, b"..".to_vec()), (file, b"first".to_vec())]);
    assert!(listed.end.is_some(), "a whole listing ends");
    let before = root.passes();
    let (entries, again) = list(listed.next, listed.end, 9);
    assert_eq!(root.passes(), before, "the end was searched for again");
    assert_eq!((entries.len(), again.next), (0, listed.next));
    assert!(again.end == listed.end);
    assert_eq!(list(0, listed.end, 9).0.len(), 3, "a listing from the start");

    for (pos, room, next) in [(0, 0, 0), (0, 1, 1), (1, 1, 2), (0, 2, 2)] {
        let (entries, stopped) = list(pos, None, room);
        assert_eq!((entries.len(), stopped.next), (room, next));
        assert!(stopped.end.is_none());
    }
    let second = root.file(dir, b"second");
    let (entries, listed) = list(listed.next, listed.end, 9);
    assert_eq!(entries, [(second, b"second".to_vec())]);

    root.remove(dir, b"first", file, false);
    root.remove(dir, b"second", second, false);
    let parent = root.fs.getattr(above).unwrap().attrs;
    root.fs.remove(above, b"dir", Remove { directory: true, expected: dir, owner: Kuid::ROOT, parent }).unwrap();
    assert_eq!(open.dirent_names(listed.next, listed.end, &mut |_, _| Ok(true)).err(), Some(Errno(ENOENT)));
}

/// A rename in the directory puts the entry past the end that a listing came
/// to, also when it leaves the directory's size, links, and times as they were.
#[test]
fn a_rename_that_leaves_the_attributes_alike_ends_a_listings_end() {
    use crate::{time::with_unix_time_ns, vfs::file::OpenFile};
    let (_registry, root) = fixture();
    with_unix_time_ns(100, 10, || {
        let dir = root.dir(root.root, b"dir");
        let file = root.file(dir, b"one");
        let open = OpenFile::new(root.fs.clone(), root.fs.open(dir).unwrap());
        let before = root.fs.getattr(dir).unwrap();
        let listed = open.dirent_names(0, None, &mut |_, _| Ok(true)).unwrap();
        root.fs.rename(dir, b"one", dir, b"two", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
        assert_eq!(root.fs.getattr(dir).unwrap(), before);
        let mut entries = Vec::new();
        open.dirent_names(listed.next, listed.end, &mut |entry, _| {
            entries.push((entry.ino, entry.name.to_vec()));
            Ok(true)
        }).unwrap();
        assert_eq!(entries, [(file, b"two".to_vec())]);
    });
}

/// The edit needs no physical pathname, so a held directory whose own path
/// is longer than PATH_MAX still unlinks a name: POSIX bounds ENAMETOOLONG
/// by the pathname given.
#[test]
fn held_directory_beyond_path_max_unlinks_a_name() {
    let (_registry, root) = fixture();
    let cred = Credentials::kernel();
    let mut dir = root.root;
    for level in 0..17u8 {
        let mut name = vec![b'a' + level; 255];
        name[0] = b'd';
        dir = root.dir(dir, &name);
    }
    root.file(dir, b"leaf");
    let held = root.fs.open(dir).unwrap();
    assert!(matches!(unlink_held(&root, &held, b"leaf", &cred), Ok(None)));
    assert_eq!(root.assert_entry(dir, b"leaf"), None);
}

fn walk(path: &[u8], cred: &Credentials) -> Result<Resolved<Vec<u8>>, u64> {
    resolve_from(path, true, None, cred)
}

fn stat(path: &[u8], cred: &Credentials) -> Result<NodeAttrs, u64> {
    let resolved = walk(path, cred)?;
    let node = resolved.handle().ok_or(ENOENT as u64)?;
    Ok(node.filesystem.getattr(node.ino)?)
}

fn terminal_attrs(parent: &crate::vfs::VNode, name: &[u8]) -> Result<Option<NodeAttrs>, Errno> {
    crate::vfs::path_cache::lookup_attrs(parent, name)
}

fn caller_attrs(path: &[u8], follow: bool, start: Option<WorkingDir>, cred: &Credentials) -> Result<NodeAttrs, u64> {
    let resolved = resolve_attrs_from(path, follow, start, cred)?;
    resolved.terminal_attrs.map(|(_, attrs)| attrs).ok_or(ENOENT as u64)
}

fn assert_callers(root: &Mount, name: &[u8], expected: Option<NodeAttrs>, check_passes: bool) {
    use crate::fs::native_namei::Mount as MountId;

    let mut path = b"/d/".to_vec();
    path.extend_from_slice(name);
    let cred = Credentials::kernel();
    let unprivileged = Credentials::user(1000, 1000);
    let dir = WorkingDir::Fs { mount: MountId(root.id), dir: root.fs.open(root.root).unwrap() };
    let expected_attrs = expected.ok_or(ENOENT as u64);
    // Allow one mount pass here for a caller that needs to open an anchor.
    // The dedicated warm absolute stat case checks the cache-only path.
    let mut passes = Vec::new();
    for (operation, follow, start) in [
        ("stat", true, None),
        ("lstat", false, None),
        ("fstatat", true, Some(dir)),
        ("exclusive create", false, None),
    ] {
        let input = if start.is_some() { &path[1..] } else { &path };
        let before = root.passes();
        assert_eq!(caller_attrs(input, follow, start, &cred), expected_attrs, "{operation}");
        passes.push((operation, root.passes() - before));
    }
    let before = root.passes();
    let access = |attrs: NodeAttrs| unprivileged.may(attrs.attrs, 4);
    assert_eq!(caller_attrs(&path, true, None, &unprivileged).map(access), expected_attrs.map(access));
    passes.push(("access", root.passes() - before));
    let before = root.passes();
    let create = resolve_create_from(&path, None, &cred).unwrap();
    passes.push(("create", root.passes() - before));
    let before = root.passes();
    let unlink = resolve_entry_from(&path, None, &cred).unwrap();
    passes.push(("unlink", root.passes() - before));
    for entry in [&create, &unlink] {
        match (entry.target, expected) {
            (Target::Inode { ino, file_type, .. }, Some(expected)) => {
                assert_eq!((ino, file_type), (expected.ino, expected.kind));
            }
            (Target::Absent { .. }, None) => {}
            (target, expected) => panic!("entry resolves to {target:?}, expected {expected:?}"),
        }
    }
    if check_passes {
        assert!(passes.iter().all(|&(_, passes)| passes <= 1), "warm caller mount passes: {passes:?}");
    }
}

#[test]
fn pathname_callers_keep_metadata_hits_across_commit_install() {
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let ino = root.file(dir, b"file");
    // Creating the child updates d's own metadata. Warm its search attrs
    // after that edit so this measures an unchanged path through install.
    drop(walk(b"/d", &Credentials::kernel()).unwrap());
    assert_eq!(root.assert_entry(dir, b"file").unwrap().ino, ino);
    root.file(root.root, b"unrelated");
    root.fs.sync().unwrap();
    root.fs.getattr(root.root).unwrap();
    let expected = Some(root.fs.read_attrs(ino).unwrap());
    assert_callers(&root, b"file", expected, true);
}

#[test]
fn pathname_callers_match_full_walk_after_edits_and_recovery() {
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let from = root.file(dir, b"from");
    let replaced = root.file(dir, b"to");
    root.fs.sync().unwrap();
    let prior = root.disk.bytes.lock().unwrap().clone();
    let old = root.assert_entry(dir, b"to").unwrap();
    assert_eq!(old.ino, replaced);
    assert_callers(&root, b"to", Some(old), false);
    root.assert_entry(dir, b"from").unwrap();
    root.fs.rename(dir, b"from", dir, b"to", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    root.fs.setattr(from, SetAttr { mode: Some(0o600), ..SetAttr::default() }).unwrap();
    let node = root.fs.open(from).unwrap();
    let write = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    root.fs.write(&node, write, b"data").unwrap();
    root.fs.resize(&node, 2, false, &|_| Ok(())).unwrap();
    drop(node);
    let changed = root.fs.read_attrs(from).unwrap();
    assert_callers(&root, b"to", Some(changed), false);
    assert_callers(&root, b"from", None, false);
    let link = root.fs.create(dir, b"link", NewNode::Symlink {
        attrs: InodeAttrs::new(0o777, 0, 0),
        target: b"to",
    }).unwrap();
    let cred = Credentials::kernel();
    assert_eq!(caller_attrs(b"/d/link", false, None, &cred), Ok(root.fs.read_attrs(link).unwrap()));
    assert_eq!(caller_attrs(b"/d/link", true, None, &cred), stat(b"/d/link", &cred));
    root.fs.sync().unwrap();
    let installed = root.disk.bytes.lock().unwrap().clone();
    root.remove(dir, b"to", from, false);
    assert_callers(&root, b"to", None, false);
    let new = root.file(dir, b"to");
    assert_callers(&root, b"to", Some(root.fs.read_attrs(new).unwrap()), false);
    let id = root.id;
    drop(root);

    for (bytes, expected) in [(prior, old), (installed, changed)] {
        let recovered = Mount::from_image(id, bytes, b"/", None, None);
        let dir = recovered.fs.lookup(recovered.root, b"d").unwrap();
        // Read the inode independently of the name and attribute caches.
        assert_eq!(recovered.fs.read_attrs(recovered.fs.lookup(dir, b"to").unwrap()), Ok(expected));
        assert_callers(&recovered, b"to", Some(expected), false);
        assert_callers(&recovered, b"to", Some(expected), true);
    }
}

#[test]
fn pathname_caller_retries_when_the_candidate_name_is_invalidated() {
    use crate::vfs::path_cache::terminal_test;

    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let old = root.file(dir, b"to");
    let replacement = root.file(dir, b"from");
    root.fs.link(old, dir, b"kept", &|_, _| Ok(())).unwrap();
    drop(walk(b"/d", &Credentials::kernel()).unwrap());
    root.assert_entry(dir, b"to").unwrap();

    let fs = root.fs.clone();
    terminal_test::after_binding(move || {
        fs.rename(dir, b"from", dir, b"to", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
        // Keep the old inode live and its new attributes cacheable. Returning
        // those attributes under the old name would join two different views.
        fs.getattr(old).unwrap();
    });
    let actual = caller_attrs(b"/d/to", true, None, &Credentials::kernel());
    let ran = terminal_test::take().is_none();
    assert!(ran, "pathname lookup did not examine its cached terminal binding");
    assert_eq!(actual, Ok(root.fs.read_attrs(replacement).unwrap()));
    assert_eq!(stat(b"/d/to", &Credentials::kernel()), actual);
}

#[test]
fn terminal_attrs_outlive_the_last_file_handle() {
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let ino = root.file(dir, b"file");
    let expected = root.assert_entry(dir, b"file").unwrap();
    let parent = root.fs.open(dir).unwrap();
    let weak = Arc::downgrade(&root.fs.open(ino).unwrap());
    assert!(weak.upgrade().is_none());

    let before = root.passes();
    assert_eq!(terminal_attrs(&parent, b"file"), Ok(Some(expected)));
    assert_eq!(root.passes() - before, 0, "cached stat reopened the file");

    root.file(root.root, b"other");
    root.fs.sync().unwrap();
    let before = root.passes();
    assert_eq!(terminal_attrs(&parent, b"file"), Ok(Some(expected)));
    assert_eq!(root.passes() - before, 0, "commit evicted the cached stat");
    assert_eq!(root.assert_entry(dir, b"file"), Some(expected));
}

#[test]
fn terminal_attrs_match_full_walk_across_namespace_edits() {
    let (_registry, root) = fixture();
    let a = root.dir(root.root, b"a");
    let b = root.dir(root.root, b"b");
    let a_before = root.assert_entry(root.root, b"a");
    assert_eq!(root.assert_entry(a, b"file"), None);
    let file = crate::time::with_unix_time(2, || root.file(a, b"file"));
    assert_ne!(root.assert_entry(root.root, b"a"), a_before);
    let before = root.assert_entry(a, b"file").unwrap();
    assert_eq!(before.ino, file);

    root.fs.link(file, b, b"alias", &|_, _| Ok(())).unwrap();
    let linked = root.assert_entry(a, b"file").unwrap();
    assert_eq!(root.assert_entry(b, b"alias"), Some(linked));
    assert_eq!(linked.nlink, before.nlink + 1);
    root.remove(b, b"alias", file, false);
    assert_eq!(root.assert_entry(b, b"alias"), None);
    assert_eq!(root.assert_entry(a, b"file").unwrap().nlink, before.nlink);

    let moved = root.dir(a, b"moved");
    let descendant = root.file(moved, b"leaf");
    let replaced = root.dir(b, b"target");
    let cred = Credentials::kernel();
    assert_eq!(stat(b"/a/moved/leaf", &cred).unwrap().ino, descendant);
    assert_eq!(root.assert_entry(b, b"target").unwrap().ino, replaced);
    root.fs.rename(a, b"moved", b, b"target", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    assert_eq!(root.assert_entry(a, b"moved"), None);
    assert_eq!(root.assert_entry(b, b"target").unwrap().ino, moved);
    assert_eq!(stat(b"/a/moved/leaf", &cred), Err(ENOENT as u64));
    assert_eq!(Some(stat(b"/b/target/leaf", &cred).unwrap()), root.assert_entry(moved, b"leaf"));

    root.remove(moved, b"leaf", descendant, false);
    assert_eq!(root.assert_entry(moved, b"leaf"), None);
    root.remove(b, b"target", moved, true);
    assert_eq!(root.assert_entry(b, b"target"), None);
    let recreated = root.dir(b, b"target");
    assert_eq!(root.assert_entry(b, b"target").unwrap().ino, recreated);
}

#[test]
fn terminal_attrs_match_full_walk_across_data_and_attribute_edits() {
    let (_registry, root) = fixture();
    let dir = root.root;
    let ino = root.file(dir, b"file");
    let old = root.assert_entry(dir, b"file").unwrap();
    root.fs.setattr(ino, SetAttr { mode: Some(0o640), ..SetAttr::default() }).unwrap();
    assert_eq!(root.assert_entry(dir, b"file").unwrap().attrs.mode & 0o777, 0o640);
    root.fs.setattr(ino, SetAttr { uid: Some(Kuid::stored(101)), gid: Some(Kgid::stored(102)), ..SetAttr::default() }).unwrap();
    let attrs = root.assert_entry(dir, b"file").unwrap().attrs;
    assert_eq!((attrs.uid, attrs.gid), (Kuid::stored(101), Kgid::stored(102)));
    let atime = Timestamp { sec: 42, nsec: 23 };
    let mtime = Timestamp { sec: 64, nsec: 11 };
    root.fs.setattr(ino, SetAttr { atime: Some(atime), mtime: Some(mtime), ..SetAttr::default() }).unwrap();
    let times = root.assert_entry(dir, b"file").unwrap().times;
    assert_eq!((times.atime, times.mtime), (atime, mtime));

    let node = root.fs.open(ino).unwrap();
    let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    root.fs.write(&node, req, b"data").unwrap();
    assert_eq!(root.assert_entry(dir, b"file").unwrap().size, old.size + 4);
    crate::time::with_unix_time(128, || root.fs.write(&node, req, b"edit")).unwrap();
    assert_eq!(root.assert_entry(dir, b"file").unwrap().times.mtime.sec, 128);
    root.fs.resize(&node, 1, false, &|_| Ok(())).unwrap();
    let before = root.assert_entry(dir, b"file").unwrap();
    assert_eq!(before.size, 1);
    root.fs.sync().unwrap();
    assert_eq!(root.assert_entry(dir, b"file"), Some(before));
}

#[test]
fn attribute_fill_does_not_undo_an_invalidation() {
    use crate::vfs::path_cache::{AttrSnapshot, PathCache};
    use std::sync::mpsc::sync_channel;

    let (_registry, root) = fixture();
    let cache = PathCache::new(root.id);
    let old = root.fs.read_attrs(root.root).unwrap();
    let mut new = old;
    new.attrs.uid = Kuid::stored(old.attrs.uid.number() + 1);
    let (reading, read_started) = sync_channel(0);
    let (written, write_finished) = sync_channel(0);
    std::thread::scope(|scope| {
        let cache = &cache;
        let reader = scope.spawn(move || {
            cache.getattr(old.ino, || {
                reading.send(()).unwrap();
                write_finished.recv().unwrap();
                Ok(AttrSnapshot { value: old, touch: None, cacheable: true })
            })
        });
        read_started.recv().unwrap();
        cache.invalidate_attrs(old.ino);
        written.send(()).unwrap();
        assert_eq!(reader.join().unwrap(), Ok(old));
    });
    assert_eq!(
        cache.getattr(old.ino, || Ok(AttrSnapshot { value: new, touch: None, cacheable: true })),
        Ok(new)
    );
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
fn d1_review_cold_anchor_reads_attributes_once() {
    let (_registry, root) = fixture();
    // A walk can race cache release, which prevents a fill from masking
    // a second attribute read with a cache hit.
    let before = root.passes();
    let mut result = None;
    assert!(crate::vfs::path_cache::release(|| {
        result = Some(walk(b"/", &Credentials::kernel()));
        true
    }));
    let resolved = result.unwrap().unwrap();
    assert!(matches!(resolved.target, Target::Inode { ino, .. } if ino == root.root));
    assert_eq!(resolved.handle().unwrap().ino, root.root);
    assert_eq!(root.passes() - before, 2, "cold anchor needs one open and one getattr");
}

#[test]
fn warm_absolute_stat_uses_no_backend_passes() {
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"dir");
    let ino = root.file(dir, b"leaf");
    let cred = Credentials::kernel();

    let path = b"/dir/leaf";
    let expected = root.fs.read_attrs(ino).unwrap();
    assert_eq!(caller_attrs(path, true, None, &cred), Ok(expected));
    let before = root.passes();
    assert_eq!(caller_attrs(path, true, None, &cred), Ok(expected));
    assert_eq!(root.passes() - before, 0, "warm stat entered BreenFS");
    assert_eq!(cached_stat(path, &cred), Some((root.id, expected)));
    assert_eq!(root.passes() - before, 0, "cache-only stat entered BreenFS");
}

/// A read that relatime leaves the access time alone for enters no mount for
/// it, and the next read or stat has the attributes still. A read after a
/// change, or a day after the last one, moves the time (mount(2), relatime).
#[test]
fn a_read_that_moves_no_access_time_keeps_the_cached_attributes() {
    use crate::time::with_unix_time;
    let (_registry, root) = fixture();
    let ino = with_unix_time(10, || root.file(root.root, b"file"));
    let node = root.fs.open(ino).unwrap();
    let write = |at| with_unix_time(at, || {
        root.fs.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false }, b"data").unwrap();
    });
    let read = |at| with_unix_time(at, || {
        assert_eq!(root.fs.read(&node, 0, &mut [0; 4]), Ok(4));
        root.fs.getattr(ino).unwrap().times.atime.sec
    });
    write(20);
    // The first read moves the time, and the next one keeps it.
    assert_eq!((read(30), read(35)), (30, 30));
    let before = root.passes();
    for at in [40, 50, 60] {
        assert_eq!(read(at), 30);
    }
    assert_eq!(root.passes(), before, "a read that moves no time entered BreenFS");
    write(70);
    assert_eq!(read(80), 80);
    with_unix_time(90, || root.fs.setattr(ino, SetAttr { mode: Some(0o600), ..SetAttr::default() })).unwrap();
    assert_eq!(read(100), 100);
    assert_eq!(read(100 + 86_399), 100);
    assert_eq!(read(100 + 86_400), 100 + 86_400);

    // After the read that moved the time, the first stat gets the attributes for
    // all that follow, and for the close, which keeps the file for the next open.
    write(200_000);
    assert_eq!(read(200_010), 200_010);
    let before = root.passes();
    assert_eq!(read(200_020), 200_010);
    assert_eq!(root.passes(), before, "a stat after the one that got the attributes entered BreenFS");
    let closed = Arc::downgrade(&node);
    crate::vfs::path_cache::keep_closed(&node);
    drop(node);
    assert!(closed.upgrade().is_some(), "the close after the read that moved the time let go of the file");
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
    assert_eq!(root.fs.remove(root.root, b"d", remove), Ok(()));
    assert_eq!(stat(b"/d", &cred), Err(ENOENT as u64));
    assert_eq!(root.fs.getattr(dir).unwrap().nlink, 0);
    drop(open);
    assert_eq!(root.fs.getattr(dir), Err(Errno(ENOENT)));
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
    let cred = Credentials::user(1000, 1000);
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
fn cached_prefix_revalidates_ancestor_names_and_search_permission() {
    let (_registry, root) = fixture();
    let a = root.dir(root.root, b"a");
    let b = root.dir(a, b"b");
    let leaf = root.file(b, b"leaf");
    let cred = Credentials::user(1000, 1000);
    let path = b"/a/b/leaf";
    let warm = |path: &[u8]| {
        assert_eq!(caller_attrs(path, true, None, &cred).unwrap().ino, leaf);
        assert_eq!(cached_stat(path, &cred).unwrap().1.ino, leaf);
    };
    warm(path);

    root.fs.setattr(a, SetAttr { mode: Some(0o700), ..SetAttr::default() }).unwrap();
    assert!(cached_stat(path, &cred).is_none());
    assert_eq!(stat(path, &cred), Err(EACCES as u64));
    root.fs.setattr(a, SetAttr { mode: Some(0o755), ..SetAttr::default() }).unwrap();
    warm(path);

    root.fs.rename(root.root, b"a", root.root, b"renamed", RenameMode::NoReplace,
        &|_, _, _, _| Ok(())).unwrap();
    assert!(cached_stat(path, &cred).is_none());
    assert_eq!(stat(path, &cred), Err(ENOENT as u64));
    let moved = b"/renamed/b/leaf";
    warm(moved);
    root.remove(b, b"leaf", leaf, false);
    assert!(cached_stat(moved, &cred).is_none());
    assert_eq!(stat(moved, &cred), Err(ENOENT as u64));
    let replacement = root.file(b, b"leaf");
    assert_eq!(caller_attrs(moved, true, None, &cred).unwrap().ino, replacement);
}

#[test]
fn a_warm_prefix_preserves_name_and_symlink_limits() {
    use crate::syscall::errno::{ELOOP, ENAMETOOLONG};
    let (_registry, root) = fixture();
    let a = root.dir(root.root, b"a");
    let leaf = root.file(a, b"leaf");
    root.fs.create(a, b"link", NewNode::Symlink {
        attrs: InodeAttrs::new(0o777, 0, 0),
        target: b"link",
    }).unwrap();
    let cred = Credentials::kernel();
    assert_eq!(caller_attrs(b"/a/leaf", true, None, &cred).unwrap().ino, leaf);
    assert_eq!(cached_stat(b"/a/leaf", &cred).unwrap().1.ino, leaf);
    assert_eq!(stat(b"/a/link", &cred), Err(ELOOP as u64));
    let mut long = b"/a/".to_vec();
    long.extend([b'x'; 256]);
    assert_eq!(stat(&long, &cred), Err(ENAMETOOLONG as u64));
}

// The invalidation counter is process-wide, and BreenFS's own checks compiled
// into this crate edit other mounts in parallel (crate::in_own_process).
#[test]
fn d1_review_write_replaces_cached_attributes_once() {
    crate::in_own_process(module_path!(), "d1_review_write_replaces_cached_attributes_once", write_replaces_once);
}

fn write_replaces_once() {
    let (_registry, root) = fixture();
    let file = root.file(root.root, b"file");
    let parent = root.fs.open(root.root).unwrap();
    let node = root.fs.open(file).unwrap();
    assert_eq!(terminal_attrs(&parent, b"file").unwrap().unwrap().size, 0);

    let (_, _, before, _) = crate::vfs::path_cache::counters();
    let write = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    root.fs.write(&node, write, b"data").unwrap();
    let (_, _, after, _) = crate::vfs::path_cache::counters();
    assert_eq!(terminal_attrs(&parent, b"file").unwrap().unwrap().size, 4);
    assert_eq!(after - before, 1, "one successful write retires the previous snapshot once");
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

type CacheWork = crate::vfs::path_cache::work_test::Work;

fn cache_work(run: impl FnOnce()) -> Vec<(CacheWork, bool)> {
    use std::{cell::RefCell, rc::Rc};
    let events = Rc::new(RefCell::new(Vec::new()));
    let recorded = events.clone();
    let observe = crate::vfs::path_cache::work_test::observe;
    observe(Some(Box::new(move |work| {
        recorded.borrow_mut().push((work, crate::breenfs::vfs::measurement::mount_excluded()));
    })));
    run();
    observe(None);
    Rc::try_unwrap(events).unwrap().into_inner()
}

#[test]
fn dev161_unlink_only_retires_the_victim_name_and_two_attribute_records() {
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let ino = root.file(dir, b"file");
    let cred = Credentials::kernel();
    assert_eq!(stat(b"/d/file", &cred).unwrap().ino, ino);

    let work = cache_work(|| {
        let result = crate::fs::native_namei::unlink_from(b"/d/file", None, &cred, &|parent, name| {
            parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
        }).unwrap();
        assert!(result.is_none(), "native unlink should complete during the walk");
    });
    let terminal: Vec<_> = work.into_iter().filter(|&(work, _)| match work {
        CacheWork::ReadAttrs(read) | CacheWork::FillName(read) | CacheWork::FillAttrs(read) => read == ino,
        _ => true,
    }).collect();
    // The edit retires the directory's attributes, then refreshes its resident
    // record in place from the inode it just rewrote (#3483, 2e92aedd0).
    assert_eq!(terminal, [
        (CacheWork::RetireName(dir), true),
        (CacheWork::RetireAttrs(dir), true),
        (CacheWork::RetireAttrs(dir), true),
        (CacheWork::RetireAttrs(ino), true),
    ]);
    assert_eq!(root.assert_entry(dir, b"file"), None);
}

#[test]
fn dev161_walk_reuses_attributes_from_the_component_walk() {
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let child = root.dir(dir, b"child");
    let cred = Credentials::kernel();
    assert_eq!(walk(b"/d/child", &cred).unwrap().handle().unwrap().ino, child);
    let work = cache_work(|| {
        assert_eq!(walk(b"/d/child", &cred).unwrap().handle().unwrap().ino, child);
    });
    assert_eq!(work, [
        (CacheWork::ReadAttrs(root.root), false),
        (CacheWork::ReadAttrs(dir), false),
        (CacheWork::ReadAttrs(child), false),
    ]);
}

#[test]
fn directory_walk_captures_refill_generation_during_the_attribute_probe() {
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let cred = Credentials::kernel();
    let held = walk(b"/d", &cred).unwrap();
    root.fs.setattr(dir, SetAttr { mode: Some(0o700), ..SetAttr::default() }).unwrap();
    // The edit refreshes a directory's resident record in place (#3483,
    // 2e92aedd0). Retire it so the walk's attribute probe misses and fills.
    root.fs.pathname_cache(dir).unwrap().invalidate_attrs(dir);

    let work = cache_work(|| {
        let resolved = walk(b"/d", &cred).unwrap();
        assert!(Arc::ptr_eq(resolved.handle().unwrap(), held.handle().unwrap()));
    });
    let probes = work.iter().filter(|&&(event, _)| event == CacheWork::ReadAttrs(dir)).count();
    assert_eq!(probes, 1, "the miss should capture the fill generation in the same set lock");
    assert!(work.contains(&(CacheWork::FillAttrs(dir), false)));
}

#[test]
fn dev161_op6_drains_more_than_one_batch_of_directory_releases() {
    let (_registry, root) = fixture();
    let pins: Vec<_> = (0..17).map(|index| {
        let ino = root.dir(root.root, format!("pin-{index}").as_bytes());
        root.fs.open(ino).unwrap()
    }).collect();
    drop(pins);
    // `release` declines without draining while another test thread
    // allocates in or releases the process-wide cache; only a release that
    // ran its drain answers the question.
    let mut drained = None;
    while drained.is_none() {
        crate::vfs::path_cache::release(|| {
            let complete = root.fs.release_path_pins().is_ok();
            drained = Some(complete);
            complete
        });
        std::thread::yield_now();
    }
    assert_eq!(drained, Some(true), "one op 6 release must consume all queued close notifications");
}

#[test]
fn dev161_create_fills_name_and_attributes_after_mount_exclusion() {
    let (_registry, root) = fixture();
    let attrs = InodeAttrs::new(0o644, 0, 0);
    let mut ino = 0;
    let work = cache_work(|| {
        root.fs.create_open(root.root, b"new", crate::vfs::NodeKind::Regular,
            &|_| Ok(attrs), &mut |node| { ino = node.ino; Ok(()) }).unwrap();
    });
    let fills: Vec<_> = work.into_iter()
        .filter(|&(work, _)| matches!(work, CacheWork::FillName(_) | CacheWork::FillAttrs(_)))
        .collect();
    assert_eq!(fills, [(CacheWork::FillName(ino), false), (CacheWork::FillAttrs(ino), false)]);
}

#[test]
fn dev161_unlink_routes_a_transient_refusal_to_the_existing_retry_path() {
    let (_registry, root) = fixture();
    let ino = root.file(root.root, b"file");
    let result = crate::fs::native_namei::unlink_from(
        b"/file", None, &Credentials::kernel(), &|parent, name| {
            parent.filesystem.unlink_file(parent.ino, name, &|_, _| {
                Err(Errno(crate::syscall_errno::EAGAIN))
            })
        },
    ).unwrap().expect("the VFS must be able to retry the unlink");
    assert!(matches!(result.target, Target::Inode { ino: found, .. } if found == ino));
    assert_eq!(root.assert_entry(root.root, b"file").unwrap().ino, ino);
}

#[test]
fn dev163_unlink_retires_resident_records_by_index() {
    use crate::vfs::path_cache::cost_test::{self, Event};
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let cache = root.fs.pathname_cache(dir).unwrap();
    let (set, bucket) = cost_test::name_location(cache, dir, b"file");
    let collider = (0..65536).map(|i| format!("file-{i}")).find(|name| {
        let (other_set, other_bucket) = cost_test::name_location(cache, dir, name.as_bytes());
        other_set == set && other_bucket != bucket
    }).unwrap();
    let other = root.file(dir, collider.as_bytes());
    let ino = root.file(dir, b"file");
    let cred = Credentials::kernel();
    assert_eq!(stat(format!("/d/{collider}").as_bytes(), &cred).unwrap().ino, other);
    assert_eq!(stat(b"/d/file", &cred).unwrap().ino, ino);

    let work = cost_test::capture(|| {
        assert_eq!(root.fs.unlink_file(dir, b"file", &|_, _| Ok(())), Some(Ok(())));
    });
    // Then the directory's in-place refresh (#3483, 2e92aedd0); no search.
    assert_eq!(work, [
        Event::NameRetireLock, Event::NameRetireProbe,
        Event::AttrRetireLock, Event::AttrRetireProbe,
    ]);
    assert_eq!(root.assert_entry(dir, b"file"), None);
}

#[test]
fn unlink_does_not_refill_the_parent_attributes_it_will_retire() {
    use crate::vfs::path_cache::cost_test::{self, Event};

    let (_registry, root) = fixture();
    let cache = root.fs.pathname_cache(root.root).unwrap();
    let anchor = cost_test::name_location(cache, root.root, b"");
    let parent = (0..64)
        .map(|i| format!("parent-{i}"))
        .find(|name| cost_test::name_location(cache, root.root, name.as_bytes()) != anchor)
        .unwrap();
    let dir = root.dir(root.root, parent.as_bytes());
    let first = root.file(dir, b"first");
    let file = root.file(dir, b"file");
    let cred = Credentials::kernel();
    let path = format!("/{parent}/file");
    assert_eq!(stat(path.as_bytes(), &cred).unwrap().ino, file);
    root.remove(dir, b"first", first, false);

    let work = cost_test::capture(|| {
        let result = crate::fs::native_namei::unlink_from(path.as_bytes(), None, &cred, &|parent, name| {
            parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
        }).unwrap();
        assert!(result.is_none());
    });
    let operations: Vec<_> = work.into_iter()
        .filter(|event| !matches!(event, Event::AttrLookup | Event::AttrSlot))
        .collect();
    assert_eq!(operations, [
        Event::NameLookupProbe, Event::AttrProbeLock, // root
        Event::NameLookupProbe, Event::AttrProbeLock, // parent
        Event::NameRetireLock, Event::NameRetireProbe, // victim
        // The parent's in-place refresh from the rewritten inode (#3483,
        // 2e92aedd0): no fill lock, BreenFS lookup or refill.
        Event::AttrRetireLock, Event::AttrRetireProbe,
    ]);
    assert_eq!(root.assert_entry(dir, b"file"), None);
}

/// Unlink takes its parent from the cached prefix (rig-check-3.md, fix 2).
/// An ancestor whose search permission was revoked after the prefix was
/// cached must refuse the edit, not hand the backend a cached parent.
#[test]
fn unlink_through_a_cached_prefix_rechecks_ancestor_search_permission() {
    let (_registry, root) = fixture();
    let a = root.dir(root.root, b"a");
    let b = root.dir(a, b"b");
    let leaf = root.file(b, b"leaf");
    let cred = Credentials::user(1000, 1000);
    let path = b"/a/b/leaf";
    let unlink = |cred: &Credentials| crate::fs::native_namei::unlink_from(path, None, cred, &|parent, name| {
        parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
    });
    assert_eq!(caller_attrs(path, true, None, &cred).unwrap().ino, leaf);
    assert_eq!(cached_stat(path, &cred).unwrap().1.ino, leaf);

    root.fs.setattr(a, SetAttr { mode: Some(0o700), ..SetAttr::default() }).unwrap();
    assert!(matches!(unlink(&cred), Err(error) if error == EACCES as u64));
    assert_eq!(root.assert_entry(b, b"leaf").unwrap().ino, leaf);

    root.fs.setattr(a, SetAttr { mode: Some(0o755), ..SetAttr::default() }).unwrap();
    assert!(matches!(unlink(&cred), Ok(None)));
    assert_eq!(root.assert_entry(b, b"leaf"), None);
}

#[test]
fn dev163_directory_open_uses_no_attribute_searches_or_cache_fills() {
    use crate::vfs::path_cache::{self, cost_test::{self, Event}, AttrSnapshot};
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let warm = root.dir(dir, b"warm");
    let cold = root.dir(dir, b"cold");
    assert!(path_cache::release(|| true));
    let cache = root.fs.pathname_cache(warm).unwrap();
    let location = |ino| cost_test::attr_location(cache, ino);
    let seed_set = |ino| {
        let (set, way) = location(ino);
        // Populate another slot before walking the real directory. The old
        // linear lookup must step over this entry to find a warm record.
        let collider = (4096..262144).find(|&candidate| {
            let (other_set, other_way) = location(candidate);
            other_set == set && other_way != way
                && [root.root, dir, warm, cold].iter().all(|&key| {
                    location(key) != (other_set, other_way)
                })
        }).unwrap();
        let mut value = root.fs.read_attrs(ino).unwrap();
        value.ino = collider;
        cache.getattr(collider, || Ok(AttrSnapshot {
            value,
            touch: None,
            cacheable: true,
        })).unwrap();
    };
    seed_set(warm);
    if location(warm).0 != location(cold).0 {
        seed_set(cold);
    }
    let cred = Credentials::kernel();
    let held = walk(b"/d/warm", &cred).unwrap();

    let resolve = |path, ino| {
        cost_test::capture(|| {
            let resolved = crate::fs::native_namei::resolve_directory_open_from(path, true, None, &cred)
                .unwrap();
            assert_eq!(resolved.handle().unwrap().ino, ino);
        })
    };
    let check_probes = |events: Vec<_>, path, lookups: &[usize]| {
        let mut slots = Vec::new();
        let mut fills = 0;
        for event in events {
            match event {
                Event::AttrLookup => slots.push(0),
                Event::AttrSlot => *slots.last_mut().unwrap() += 1,
                Event::Fill => fills += 1,
                _ => {}
            }
        }
        assert_eq!(slots, lookups, "{path}: slots examined per attribute lookup");
        assert_eq!(fills, 0, "{path}: cache fills");
    };
    // The first open builds the cached prefix `d` (`/`'s search check), then
    // reads `d` and the leaf; the second reuses the prefix.
    check_probes(resolve(b"/d/warm", warm), "warm directory", &[1, 1, 1]);
    check_probes(resolve(b"/d/cold", cold), "cold directory", &[1, 1]);
    assert_eq!(held.handle().unwrap().ino, warm);
}

#[test]
fn directory_open_keeps_a_warm_ancestor_after_a_same_set_fill() {
    use crate::fs::native_namei::resolve_directory_open_from;
    use crate::vfs::path_cache::cost_test::{self, Event};

    let (_registry, root) = fixture();
    let cache = root.fs.pathname_cache(root.root).unwrap();
    let location = |parent, name: &[u8]| cost_test::name_location(cache, parent, name);
    let anchor_set = location(root.root, b"").0;
    let ancestor_name = (0..64)
        .map(|i| format!("target-{i}"))
        .find(|name| location(root.root, name.as_bytes()).0 != anchor_set)
        .unwrap();
    let ancestor = root.dir(root.root, ancestor_name.as_bytes());
    let (ancestor_set, ancestor_bucket) = location(root.root, ancestor_name.as_bytes());
    let leaf_name = (0..64)
        .map(|i| format!("leaf-{i}"))
        .find(|name| ![anchor_set, ancestor_set].contains(&location(ancestor, name.as_bytes()).0))
        .unwrap();
    let leaf = root.dir(ancestor, leaf_name.as_bytes());
    let leaf_set = location(ancestor, leaf_name.as_bytes()).0;
    let other_names = || (0..65536).map(|i| format!("other-{i}"));
    let control = other_names()
        .find(|name| ![anchor_set, ancestor_set, leaf_set].contains(&location(root.root, name.as_bytes()).0))
        .unwrap();
    let collision = other_names()
        .find(|name| {
            let (set, bucket) = location(root.root, name.as_bytes());
            set == ancestor_set && bucket != ancestor_bucket
        })
        .unwrap();
    let alias = (0..4_000_000)
        .map(|i| format!("alias-{i}"))
        .find(|name| location(root.root, name.as_bytes()) == (ancestor_set, ancestor_bucket))
        .unwrap();
    root.dir(root.root, control.as_bytes());
    let colliding_dir = root.dir(root.root, collision.as_bytes());
    let aliased_dir = root.dir(root.root, alias.as_bytes());

    let cred = Credentials::kernel();
    let path = format!("/{ancestor_name}/{leaf_name}");
    drop(walk(path.as_bytes(), &cred).unwrap());
    let open_lookups = |path: &str, ino| {
        cost_test::capture(|| {
            let resolved = resolve_directory_open_from(path.as_bytes(), true, None, &cred).unwrap();
            assert_eq!(resolved.handle().unwrap().ino, ino);
        })
        .into_iter()
        .filter(|event| *event == Event::BackendLookup)
        .count()
    };
    assert_eq!(open_lookups(&path, leaf), 0, "warm path");
    drop(walk(format!("/{control}").as_bytes(), &cred).unwrap());
    assert_eq!(open_lookups(&path, leaf), 0, "after a noncolliding directory fill");
    let colliding_path = format!("/{collision}");
    drop(walk(colliding_path.as_bytes(), &cred).unwrap());
    assert_eq!(
        core::array::from_fn::<_, 4, _>(|_| open_lookups(&path, leaf)),
        [0; 4],
        "after a directory fill in the ancestor's set at a different bucket",
    );

    // A warm open of `path` reaches the ancestor through the cached prefix,
    // which revalidates its binding without probing it, so the ancestor's
    // own open refreshes its pin. It was then read most recently. A third
    // directory gets a pin even in the same bucket, and evicts the
    // unrefreshed directory.
    assert_eq!(open_lookups(&format!("/{ancestor_name}"), ancestor), 0);
    let aliased_path = format!("/{alias}");
    drop(walk(aliased_path.as_bytes(), &cred).unwrap());
    assert_eq!(open_lookups(&path, leaf), 0);
    assert_eq!(open_lookups(&aliased_path, aliased_dir), 0);
    assert_eq!(
        core::array::from_fn::<_, 2, _>(|_| open_lookups(&colliding_path, colliding_dir)),
        [1; 2],
    );
}

#[test]
fn rename_and_rmdir_drop_the_second_directory_pin_in_a_bucket() {
    use crate::vfs::path_cache::cost_test::{self, Event};

    let (_registry, root) = fixture();
    let cache = root.fs.pathname_cache(root.root).unwrap();
    let location = |name: &[u8]| cost_test::name_location(cache, root.root, name);
    let anchor_set = location(b"").0;
    let first = (0..64)
        .map(|i| format!("first-{i}"))
        .find(|name| location(name.as_bytes()).0 != anchor_set)
        .unwrap();
    let bucket = location(first.as_bytes());
    let second = (0..4_000_000)
        .map(|i| format!("second-{i}"))
        .find(|name| location(name.as_bytes()) == bucket)
        .unwrap();
    let dest = (0..64)
        .map(|i| format!("dest-{i}"))
        .find(|name| location(name.as_bytes()).0 != bucket.0)
        .unwrap();
    let first_ino = root.dir(root.root, first.as_bytes());
    let cred = Credentials::kernel();
    let first_path = format!("/{first}");
    let second_path = format!("/{second}");
    drop(walk(first_path.as_bytes(), &cred).unwrap());

    for rename in [true, false] {
        let second_ino = root.dir(root.root, second.as_bytes());
        let pinned = walk(second_path.as_bytes(), &cred).unwrap();
        assert_eq!(pinned.handle().unwrap().ino, second_ino);
        let pin = Arc::downgrade(pinned.handle().unwrap());
        drop(pinned);
        assert!(pin.upgrade().is_some(), "the cache must hold the directory pin");

        let work = cost_test::capture(|| {
            if rename {
                root.fs.rename(root.root, second.as_bytes(), root.root, dest.as_bytes(),
                    RenameMode::NoReplace, &|_, _, _, _| Ok(())).unwrap();
            } else {
                root.remove(root.root, second.as_bytes(), second_ino, true);
            }
        });
        assert_eq!(work.iter().filter(|&&event| event == Event::NameRetireProbe).count(), 2);
        assert!(pin.upgrade().is_none(), "mutation must drop the old pin");
        assert_eq!(stat(second_path.as_bytes(), &cred), Err(ENOENT as u64));
        assert_eq!(stat(first_path.as_bytes(), &cred).unwrap().ino, first_ino);
        if rename {
            // Use the backend comparison without retaining a pin in the source bucket.
            assert_eq!(root.assert_entry(root.root, dest.as_bytes()).unwrap().ino, second_ino);
        }
    }
}

/// A mount-table entry this check registered, removed when the check ends.
struct Registered(usize);

impl Drop for Registered {
    fn drop(&mut self) {
        let _ = mount::unmount(self.0, true);
    }
}

fn cached_stat(path: &[u8], cred: &Credentials) -> Option<(usize, NodeAttrs)> {
    let mut room = core::mem::MaybeUninit::uninit();
    crate::fs::native_namei::cached_stat_from(path, true, None, cred, &mut room).map(|(device, attrs)| (device, *attrs))
}

/// A writable BreenFS with one regular file, not yet in the mount table.
fn unregistered_with_leaf() -> (usize, Arc<BreenFs<NoWait>>, u64, NodeAttrs) {
    let id = mount::allocate_id().unwrap();
    let disk = Arc::new(Disk { bytes: Mutex::new(image()), writable: true });
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(NoWait)), id, 1).unwrap();
    let root = fs.root().unwrap();
    let leaf = fs.create(root, b"leaf", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let attrs = fs.read_attrs(leaf).unwrap();
    (id, fs, root, attrs)
}

/// Stat /a, /a/b and /a/b/leaf twice: a directory's attributes are cached
/// once it has been a terminal, as bbench's repeated stats leave them.
fn warm_leaf(cred: &Credentials, expected: NodeAttrs) {
    for _ in 0..2 {
        for prefix in [&b"/a"[..], b"/a/b"] {
            caller_attrs(prefix, true, None, cred).unwrap();
        }
        assert_eq!(caller_attrs(b"/a/b/leaf", true, None, cred), Ok(expected));
    }
}

// S1 fix 2 (plan section 22): a warm cache-only stat of bbench's path shape,
// with virtual mounts and a cover elsewhere in the root mount, reads the
// mount table once. Main asks it 2 per directory component plus 3 and 1.
#[test]
fn cached_stat_reads_the_mount_table_once() {
    let (_registry, root) = fixture();
    let mut dir = root.root;
    for name in ["home", "bench", "data", "run-0", "sample-0", "0000", "a", "b", "c", "d"] {
        dir = root.dir(dir, name.as_bytes());
    }
    let ino = root.file(dir, b"artifact-0000.o");
    let path = b"/home/bench/data/run-0/sample-0/0000/a/b/c/d/artifact-0000.o";
    let _dev = Registered(mount::mount("/dev", "devfs"));
    let _proc = Registered(mount::mount("/proc", "proc"));
    let covered = root.dir(root.root, b"covered");
    let over = Mount::new(b"/covered", Some((root.id, covered)), Some((root.id, root.root)));
    let cred = Credentials::kernel();
    let expected = root.fs.read_attrs(ino).unwrap();
    assert_eq!(caller_attrs(path, true, None, &cred), Ok(expected));

    let (cached, reads) = mount::acquisition_test::count(|| cached_stat(path, &cred));
    assert_eq!(cached, Some((root.id, expected)));
    assert_eq!(reads, 1, "mount-table acquisitions for one cached stat");
    drop(over);
}

// A covered directory or a virtual cover on the path still ends the
// cache-only walk, so newfstatat's full walk crosses into the other mount.
#[test]
fn cached_stat_gives_up_at_each_crossing() {
    let (_registry, root) = fixture();
    let a = root.dir(root.root, b"a");
    let b = root.dir(a, b"b");
    let ino = root.file(b, b"leaf");
    let cred = Credentials::kernel();
    let expected = root.fs.read_attrs(ino).unwrap();
    let warm = || warm_leaf(&cred, expected);
    warm();
    assert_eq!(cached_stat(b"/a/b/leaf", &cred), Some((root.id, expected)));
    {
        let (id, fs, fs_root, replacement) = unregistered_with_leaf();
        mount::register(mount::MountPoint::new(id, b"/a/b".to_vec(), "breenfs", MountFlags::default(),
            mount::Backend::Fs(fs), fs_root, Some((root.id, b)), Some((root.id, root.root))).unwrap()).unwrap();
        let _over = Registered(id);
        assert_eq!(cached_stat(b"/a/b/leaf", &cred), None, "a cover on the path");
        assert_eq!(caller_attrs(b"/a/b/leaf", true, None, &cred), Ok(replacement));
    }
    // A table change retires the cache's view (path_cache::View); refill it.
    warm();
    assert_eq!(cached_stat(b"/a/b/leaf", &cred), Some((root.id, expected)));
    {
        let _virtual = Registered(mount::mount("/a", "proc"));
        assert_eq!(cached_stat(b"/a/b/leaf", &cred), None, "a virtual cover on the path");
    }
    warm();
    assert_eq!(cached_stat(b"/a/b/leaf", &cred), Some((root.id, expected)));
}

/// A file that its last reader closed opens again without its mount, and is
/// closed for every edit that asks: none leaves it an orphan, and its mount
/// goes without it.
#[test]
fn a_file_that_its_last_reader_closed_opens_again_from_the_cache() {
    use crate::fs::native_namei::unlink_from;
    use crate::vfs::path_cache::{forget_closed, keep_closed};
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let cred = Credentials::kernel();
    let open = |path: &[u8]| walk(path, &cred).unwrap().handle().unwrap().clone();
    let close = |node: Arc<crate::vfs::VNode>| keep_closed(&node);
    let read = |path: &[u8]| {
        close(open(path));
        close(open(path));
    };
    let unlink = |path: &[u8]| unlink_from(path, None, &cred, &|parent, name| {
        parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
    }).map(|rest| rest.is_none());
    let rename = |from: &[u8], to: &[u8]| {
        root.fs.rename(dir, from, dir, to, RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    };
    let passes = |run: &dyn Fn()| {
        let before = root.passes();
        run();
        root.passes() - before
    };
    let gone = |ino| assert_eq!(root.fs.getattr(ino), Err(Errno(ENOENT)));

    let file = root.file(dir, b"file");
    read(b"/d/file");
    assert_eq!(passes(&|| read(b"/d/file")), 0, "a file that was just closed was opened by its mount");
    // An unlink costs what that of any closed file does, and leaves no orphan.
    let other = root.file(dir, b"other");
    drop(open(b"/d/other"));
    let closed = passes(&|| assert_eq!(unlink(b"/d/other"), Ok(true)));
    gone(other);
    assert_eq!(passes(&|| assert_eq!(unlink(b"/d/file"), Ok(true))), closed);
    gone(file);

    // Replaced by a rename, after one of its two names went.
    let from = root.file(dir, b"from");
    let to = root.file(dir, b"to");
    root.fs.link(to, dir, b"alias", &|_, _| Ok(())).unwrap();
    read(b"/d/alias");
    root.remove(dir, b"alias", to, false);
    assert_eq!(root.fs.getattr(to).unwrap().nlink, 1);
    read(b"/d/to");
    rename(b"from", b"to");
    gone(to);
    assert_eq!(open(b"/d/to").ino, from);

    // One whose last name went while it was open is not held.
    let held = open(b"/d/to");
    root.remove(dir, b"to", from, false);
    assert_eq!(root.fs.getattr(from).unwrap().nlink, 0);
    close(held);
    gone(from);

    // A writer's close lets go of it, and so does an unmount.
    root.file(dir, b"last");
    read(b"/d/last");
    let writer = open(b"/d/last");
    let last = Arc::downgrade(&writer);
    forget_closed(&writer);
    drop(writer);
    assert!(last.upgrade().is_none());
    read(b"/d/last");
    let last = Arc::downgrade(&open(b"/d/last"));
    assert!(last.upgrade().is_some());
    drop(root);
    assert!(last.upgrade().is_none(), "a closed file outlived its mount");
}

/// A path below one mount, such as `/home`, is answered from the cache as one
/// in the root mount is, and each change above, at, and below the mount point
/// is seen by the next stat, open, and unlink.
#[test]
fn a_warm_prefix_crosses_into_a_mount() {
    use crate::fs::native_namei::unlink_from;
    let (_registry, root) = fixture();
    let above = root.dir(root.root, b"above");
    let point = root.dir(above, b"home");
    let hidden = root.file(point, b"leaf");
    let home = Mount::new(b"/above/home", Some((root.id, point)), Some((root.id, above)));
    let dir = home.dir(home.root, b"dir");
    let leaf = home.file(dir, b"leaf");
    let top = home.file(home.root, b"leaf");
    let user = Credentials::user(1000, 1000);
    let path = b"/above/home/dir/leaf";
    let mode = |mount: &Mount, ino, mode| {
        mount.fs.setattr(ino, SetAttr { mode: Some(mode), ..SetAttr::default() }).unwrap();
    };
    let warm = |path: &[u8], ino| {
        for _ in 0..2 {
            for (at, _) in path.iter().enumerate().skip(1).filter(|(_, byte)| **byte == b'/') {
                caller_attrs(&path[..at], true, None, &user).unwrap();
            }
            assert_eq!(caller_attrs(path, true, None, &user).unwrap().ino, ino);
        }
        assert_eq!(cached_stat(path, &user).map(|(device, attrs)| (device, attrs.ino)), Some((home.id, ino)));
    };
    warm(b"/above/home/leaf", top);
    warm(path, leaf);
    let before = (root.passes(), home.passes());
    let (found, acquisitions) = mount::acquisition_test::count(|| walk(path, &user).unwrap().target);
    assert!(matches!(found, Target::Inode { mount, ino, .. } if (mount.0, ino) == (home.id, leaf)));
    assert_eq!(acquisitions, 2, "an open below a mount asks the table once, and counts its use of the mount");
    assert_eq!(root.passes(), before.0, "an open below a mount entered the root filesystem");

    // Search permission above the mount point, at the mount's root, and below.
    for (mount, ino) in [(&root, above), (&home, home.root), (&home, dir)] {
        mode(mount, ino, 0o700);
        assert!(cached_stat(path, &user).is_none());
        assert_eq!(caller_attrs(path, true, None, &user), Err(EACCES as u64));
        mode(mount, ino, 0o755);
        warm(path, leaf);
    }
    // The directory that the mount covers is not on the way.
    mode(&root, point, 0o700);
    assert_eq!(caller_attrs(path, true, None, &user).unwrap().ino, leaf);
    mode(&root, point, 0o755);

    root.fs.rename(root.root, b"above", root.root, b"moved", RenameMode::NoReplace, &|_, _, _, _| Ok(())).unwrap();
    assert!(cached_stat(path, &user).is_none());
    assert_eq!(caller_attrs(path, true, None, &user), Err(ENOENT as u64));
    root.fs.rename(root.root, b"moved", root.root, b"above", RenameMode::NoReplace, &|_, _, _, _| Ok(())).unwrap();
    warm(path, leaf);

    // No edit goes through a mount that is read-only now.
    let unlink = || unlink_from(path, None, &user, &|parent, name| {
        parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
    });
    mount::set_flags(home.id, MountFlags { read_only: true, ..MountFlags::default() }).unwrap();
    warm(path, leaf);
    assert!(matches!(unlink(), Ok(Some(_))));
    mount::set_flags(home.id, MountFlags::default()).unwrap();
    warm(path, leaf);
    assert!(matches!(unlink(), Ok(None)));
    assert_eq!(caller_attrs(path, true, None, &user), Err(ENOENT as u64));

    warm(b"/above/home/leaf", top);
    drop(home);
    assert!(cached_stat(b"/above/home/leaf", &user).is_none());
    assert_eq!(caller_attrs(b"/above/home/leaf", true, None, &user).unwrap().ino, hidden);
}

// A mount or unmount published while the cache-only walk is between
// components yields no cached answer, so the caller walks the new table.
#[test]
fn cached_stat_answers_from_one_table_across_a_racing_mount() {
    let (_registry, root) = fixture();
    let a = root.dir(root.root, b"a");
    let b = root.dir(a, b"b");
    let ino = root.file(b, b"leaf");
    let cred = Credentials::kernel();
    let expected = root.fs.read_attrs(ino).unwrap();
    let warm = || warm_leaf(&cred, expected);
    warm();
    assert_eq!(cached_stat(b"/a/b/leaf", &cred), Some((root.id, expected)));

    // Run `change` when the walk probes /a/b's attributes, after it has
    // checked /a and before it checks /a/b against the mount table.
    let during_walk = |change: Box<dyn FnOnce()>| {
        let mut change = Some(change);
        let ran = std::rc::Rc::new(std::cell::Cell::new(false));
        let done = ran.clone();
        crate::vfs::path_cache::work_test::observe(Some(Box::new(move |work| {
            if work == CacheWork::ReadAttrs(b) {
                if let Some(change) = change.take() {
                    change();
                    done.set(true);
                }
            }
        })));
        let cached = cached_stat(b"/a/b/leaf", &cred);
        crate::vfs::path_cache::work_test::observe(None);
        assert!(ran.get(), "the table change ran inside the cache-only walk");
        cached
    };

    let (id, fs, fs_root, replacement) = unregistered_with_leaf();
    let entry = mount::MountPoint::new(id, b"/a/b".to_vec(), "breenfs", MountFlags::default(),
        mount::Backend::Fs(fs), fs_root, Some((root.id, b)), Some((root.id, root.root))).unwrap();
    let cached = during_walk(Box::new(move || mount::register(entry).unwrap()));
    let _over = Registered(id);
    assert_eq!(cached, None, "a mount over /a/b during the walk");
    assert_eq!(caller_attrs(b"/a/b/leaf", true, None, &cred), Ok(replacement));
    drop(_over);
    let elsewhere = mount::mount("/elsewhere", "proc");
    // A table change retires the cache's view (path_cache::View); refill it.
    warm();
    assert_eq!(cached_stat(b"/a/b/leaf", &cred), Some((root.id, expected)));
    let cached = during_walk(Box::new(move || mount::unmount(elsewhere, true).unwrap()));
    assert_eq!(cached, None, "an unmount during the walk");
    warm();
    assert_eq!(cached_stat(b"/a/b/leaf", &cred), Some((root.id, expected)));
}


// S1 fix 4 (plan section 25): the full walk that openat, create and unlink
// take reads the mount table once, on the rig's bbench path shape (10
// components in the root mount, /dev and /proc virtual mounts, a cover
// elsewhere). Main asks it 5 times for the first component (the namespace
// root twice, its virtual cover, its filesystem, its cover), twice for each
// later directory and once for the final name: 22 here.
#[test]
fn open_walks_read_the_mount_table_once() {
    use crate::fs::native_namei::{resolve_directory_open_from, unlink_from};
    use mount::acquisition_test::count;
    let (_registry, root) = fixture();
    let mut dir = root.root;
    for name in ["etc", "breenix", "test-ssh", "home", "bbench", "data", "run-0", "sample-0", "0000"] {
        dir = root.dir(dir, name.as_bytes());
    }
    let ino = root.file(dir, b"artifact-0000.o");
    let parent = b"/etc/breenix/test-ssh/home/bbench/data/run-0/sample-0/0000";
    let existing = b"/etc/breenix/test-ssh/home/bbench/data/run-0/sample-0/0000/artifact-0000.o";
    let absent = b"/etc/breenix/test-ssh/home/bbench/data/run-0/sample-0/0000/artifact-0001.o";
    let _dev = Registered(mount::mount("/dev", "devfs"));
    let _proc = Registered(mount::mount("/proc", "proc"));
    let covered = root.dir(root.root, b"covered");
    let over = Mount::new(b"/covered", Some((root.id, covered)), Some((root.id, root.root)));
    let cred = Credentials::kernel();
    let found = |target: Target| match target {
        Target::Inode { mount, ino, .. } => Some((mount.0, ino)),
        Target::Absent { mount, parent } => Some((mount.0, parent)),
        _ => None,
    };

    let (open, open_reads) = count(|| resolve_from(existing, true, None, &cred).map(|r| found(r.target)));
    let (create, create_reads) = count(|| resolve_from(absent, true, None, &cred).map(|r| found(r.target)));
    let (exclusive, exclusive_reads) =
        count(|| resolve_attrs_from(absent, false, None, &cred).map(|r| found(r.target)));
    let (directory, directory_reads) =
        count(|| resolve_directory_open_from(parent, true, None, &cred).map(|r| found(r.target)));
    let (unlinked, unlink_reads) = count(|| {
        unlink_from(existing, None, &cred, &|parent, name| {
            parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
        })
        .map(|resolved| resolved.is_none())
    });
    assert_eq!(open, Ok(Some((root.id, ino))));
    assert_eq!(create, Ok(Some((root.id, dir))));
    assert_eq!(exclusive, Ok(Some((root.id, dir))));
    assert_eq!(directory, Ok(Some((root.id, dir))));
    assert_eq!(unlinked, Ok(true), "native unlink completes during the walk");
    assert_eq!(root.assert_entry(dir, b"artifact-0000.o"), None);
    assert_eq!(
        [open_reads, create_reads, exclusive_reads, directory_reads, unlink_reads],
        [1; 5],
        "mount-table acquisitions per walk: open, O_CREAT, O_CREAT|O_EXCL, O_DIRECTORY, unlink"
    );
    drop(over);
}

// A walk crosses covers and virtual covers inside a mount other than the
// root mount, and back out with `..`, as main does.
#[test]
fn open_walks_cross_nested_mounts_as_before() {
    let (_registry, root) = fixture();
    let outer = root.dir(root.root, b"outer");
    let a = Mount::new(b"/outer", Some((root.id, outer)), Some((root.id, root.root)));
    let inner = a.dir(a.root, b"inner");
    let in_a = a.file(a.root, b"file");
    let b = Mount::new(b"/outer/inner", Some((a.id, inner)), Some((a.id, a.root)));
    let leaf = b.file(b.root, b"leaf");
    let _proc = Registered(mount::mount("/outer/proc", "proc"));
    let cred = Credentials::kernel();
    let target = |path: &[u8]| resolve_from(path, true, None, &cred).map(|r| r.target);
    assert!(matches!(target(b"/outer/inner/leaf"), Ok(Target::Inode { mount, ino, .. })
        if mount.0 == b.id && ino == leaf));
    assert!(matches!(target(b"/outer/inner/../file"), Ok(Target::Inode { mount, ino, .. })
        if mount.0 == a.id && ino == in_a));
    assert!(matches!(target(b"/outer/inner/absent"), Ok(Target::Absent { mount, parent })
        if mount.0 == b.id && parent == b.root));
    assert!(matches!(target(b"/outer/proc"), Ok(Target::Virtual)));
    drop(b);
    drop(a);
}

// A mount or unmount published just before any one of the walk's
// mount-table acquisitions gives the answer of the table before it or the
// table after it. Main crosses into /m from one acquisition and asks for its
// filesystem in a later one, so an unmount between them makes the walk fail
// with ENOENT, which neither table gives.
#[test]
fn a_walk_answers_from_one_table_across_a_racing_mount() {
    use mount::acquisition_test::{before, withdraw};
    let (_registry, root) = fixture();
    let m = root.dir(root.root, b"m");
    let below = root.file(m, b"leaf");
    let cred = Credentials::kernel();
    let answer = || match resolve_from(b"/m/leaf", true, None, &cred) {
        Ok(resolved) => match resolved.target {
            Target::Inode { mount, ino, .. } => Ok((mount.0, ino)),
            other => Err(format!("{other:?}")),
        },
        Err(errno) => Err(format!("errno {errno}")),
    };
    let entry = |id, fs: Arc<BreenFs<NoWait>>, fs_root| {
        mount::MountPoint::new(id, b"/m".to_vec(), "breenfs", MountFlags::default(),
            mount::Backend::Fs(fs), fs_root, Some((root.id, m)), Some((root.id, root.root))).unwrap()
    };
    let under = Ok((root.id, below));

    let mut changes = 0;
    for n in 1..64 {
        let (id, fs, fs_root, attrs) = unregistered_with_leaf();
        mount::register(entry(id, fs, fs_root)).unwrap();
        before(n, Box::new(move || mount::unmount(id, true).unwrap()));
        let got = answer();
        if withdraw() {
            mount::unmount(id, true).unwrap();
            break;
        }
        changes += 1;
        assert!(got == Ok((id, attrs.ino)) || got == under, "unmount before acquisition {n}: {got:?}");
    }
    assert!(changes >= 2, "the unmount ran before {changes} acquisitions");

    changes = 0;
    for n in 1..64 {
        let (id, fs, fs_root, attrs) = unregistered_with_leaf();
        let added = entry(id, fs, fs_root);
        before(n, Box::new(move || mount::register(added).unwrap()));
        let got = answer();
        if withdraw() {
            break;
        }
        let _over = Registered(id);
        changes += 1;
        assert!(got == under || got == Ok((id, attrs.ino)), "mount before acquisition {n}: {got:?}");
    }
    assert!(changes >= 1, "the mount ran before {changes} acquisitions");
}

// A mount published after the walk copied the table and before it reaches
// the cover: the walk's answer, and the unlink callback's edit, are those of
// the table the syscall acts on. An O_CREAT|O_EXCL walk and an unlink of
// /m/... select the new mount, as main's live crossing does, not the
// directory below it.
#[test]
fn a_mount_after_the_view_moves_the_create_and_the_unlink() {
    use crate::fs::native_namei::unlink_from;
    use mount::acquisition_test::{after_views, views_left};
    let (_registry, root) = fixture();
    let m = root.dir(root.root, b"m");
    root.file(m, b"leaf");
    let cred = Credentials::kernel();
    let entry = |id, fs: Arc<BreenFs<NoWait>>, fs_root| {
        mount::MountPoint::new(id, b"/m".to_vec(), "breenfs", MountFlags::default(),
            mount::Backend::Fs(fs), fs_root, Some((root.id, m)), Some((root.id, root.root))).unwrap()
    };
    let publish = |id, fs: Arc<BreenFs<NoWait>>, fs_root| {
        let mut entry = Some(entry(id, fs, fs_root));
        Box::new(move || {
            if let Some(entry) = entry.take() {
                mount::register(entry).unwrap();
            }
        }) as Box<dyn FnMut()>
    };

    let (id, fs, fs_root, _) = unregistered_with_leaf();
    after_views(1, publish(id, fs, fs_root));
    let created = resolve_attrs_from(b"/m/new", false, None, &cred).map(|r| match r.target {
        Target::Absent { mount, parent } => Some((mount.0, parent)),
        _ => None,
    });
    assert_eq!(views_left(), 0, "the mount ran after the walk's first view");
    let over = Registered(id);
    assert_eq!(created, Ok(Some((id, fs_root))), "O_CREAT|O_EXCL creates in the new mount");
    drop(over);

    let (id, fs, fs_root, _) = unregistered_with_leaf();
    after_views(1, publish(id, fs.clone(), fs_root));
    let edited = std::cell::Cell::new(None);
    let unlinked = unlink_from(b"/m/leaf", None, &cred, &|parent, name| {
        edited.set(Some(parent.mount));
        parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
    })
    .map(|resolved| resolved.is_none());
    assert_eq!(views_left(), 0, "the mount ran after the walk's first view");
    let over = Registered(id);
    assert_eq!((unlinked, edited.get()), (Ok(true), Some(id)), "unlink edits the new mount");
    let above = fs.lookup_open(&fs.open(fs_root).unwrap(), b"leaf").map(|node| node.ino);
    assert_eq!(above, Err(Errno(ENOENT)), "the leaf above the cover is removed");
    assert!(root.assert_entry(m, b"leaf").is_some(), "the leaf below the cover is kept");
    drop(over);
}

// A walk whose view goes stale on each of its attempts finishes on the live
// table, as main's walk resolved a pathname (DEV-234(2)): its answer and its
// edit are the ones main gives for the table, not EAGAIN, for which main's
// walk (0f5d81827) has no return. The churn runs only after a view copy, so
// the table holds still once the walk stops copying.
#[test]
fn a_walk_out_of_restarts_finishes_on_the_live_table() {
    use crate::fs::native_namei::unlink_from;
    use mount::acquisition_test::{after_views, views_left};
    use std::{cell::Cell, rc::Rc};
    let (_registry, root) = fixture();
    let m = root.dir(root.root, b"m");
    let below = root.file(m, b"leaf");
    let cred = Credentials::kernel();
    let entry = move |id, fs: Arc<BreenFs<NoWait>>, fs_root| {
        mount::MountPoint::new(id, b"/m".to_vec(), "breenfs", MountFlags::default(),
            mount::Backend::Fs(fs), fs_root, Some((root.id, m)), Some((root.id, root.root))).unwrap()
    };

    // Each copy is followed by an unmount of the /m it copied and a new
    // mount over /m: each attempt's crossing names a retired mount. Main
    // opens the leaf of the mount over /m when the walk resolves.
    let (id, fs, fs_root, attrs) = unregistered_with_leaf();
    mount::register(entry(id, fs, fs_root)).unwrap();
    let current = Rc::new(Cell::new((id, attrs.ino)));
    let replaced = current.clone();
    after_views(64, Box::new(move || {
        mount::unmount(replaced.get().0, true).unwrap();
        let (id, fs, fs_root, attrs) = unregistered_with_leaf();
        mount::register(entry(id, fs, fs_root)).unwrap();
        replaced.set((id, attrs.ino));
    }));
    let got = resolve_from(b"/m/leaf", true, None, &cred).map(|r| match r.target {
        Target::Inode { mount, ino, .. } => Some((mount.0, ino)),
        _ => None,
    });
    assert!(views_left() < 64, "the table changed after a view");
    let over = Registered(current.get().0);
    assert_eq!(got, Ok(Some(current.get())), "exhausted open answers as main: the leaf above the cover");
    drop(over);

    // Each copy is followed by a mount and unmount elsewhere, while /m
    // stays. Main's unlink edits the leaf in the mount over /m, once.
    let (id, fs, fs_root, _) = unregistered_with_leaf();
    mount::register(entry(id, fs.clone(), fs_root)).unwrap();
    let over = Registered(id);
    after_views(64, Box::new(|| {
        let elsewhere = mount::mount("/elsewhere", "proc");
        mount::unmount(elsewhere, true).unwrap();
    }));
    let edits = Cell::new(Vec::new());
    let unlinked = unlink_from(b"/m/leaf", None, &cred, &|parent, name| {
        let mut seen = edits.take();
        seen.push(parent.mount);
        edits.set(seen);
        parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(()))
    })
    .map(|resolved| resolved.is_none());
    assert!(views_left() < 64, "the table changed after a view");
    assert_eq!((unlinked, edits.take()), (Ok(true), vec![id]), "exhausted unlink edits as main, once, in the new mount");
    let above = fs.lookup_open(&fs.open(fs_root).unwrap(), b"leaf").map(|node| node.ino);
    assert_eq!(above, Err(Errno(ENOENT)), "the leaf above the cover is removed");
    assert_eq!(root.assert_entry(m, b"leaf").map(|attrs| attrs.ino), Some(below), "the leaf below the cover is kept");
    drop(over);
}

// sys_open_from's retries (DEV-234(2)). Main retried only a lost create race
// (EEXIST without O_EXCL), up to 16 attempts, before EAGAIN. Topology retries
// must not spend that bound: after 15 of them, one lost race still gets the
// attempt main gives it to open the file the other create made.
#[test]
fn topology_retries_leave_main_its_create_race_attempts() {
    use crate::vfs::open_retries::OpenRetries;
    let mut retries = OpenRetries::new();
    let churned = (0..64).take_while(|_| retries.retry_topology(true)).count();
    assert_eq!(churned, 15, "the 16th walk acts without the topology check");
    assert!(retries.retry_race(), "a lost race after mount churn retries, as main did");

    let mut retries = OpenRetries::new();
    let races = (0..64).take_while(|_| retries.retry_race()).count();
    assert_eq!(races, 15, "main's 16 attempts, then EAGAIN");
}

// #3626 review Minor: OpenRetries::retry_probe, which sys_open_from asks after
// a probe's create fails, allows one retry for EEXIST, or EROFS from a mount
// that went read-only while the create waited (an existing file still opens),
// and the retry ends the probe. Defect caught: dropping EROFS from the retry,
// or retrying more than once. This checks the helper's state transition only;
// whether sys_open_from asks it and resolves again is not observed here: the
// syscall's loop has no host harness, and a scan of its source text passed
// with the call commented out (#3631 review). Named for what it checks
// (#3634 review).
#[test]
fn retry_probe_allows_one_retry_after_eexist_or_erofs() {
    use crate::vfs::open_retries::OpenRetries;
    for errno in [EEXIST, EROFS] {
        let mut probe = true;
        assert!(OpenRetries::retry_probe(&mut probe, Errno(errno)), "errno {errno} resolves again");
        assert!(!OpenRetries::retry_probe(&mut probe, Errno(errno)), "errno {errno} again ends the open");
    }
    let mut probe = true;
    assert!(!OpenRetries::retry_probe(&mut probe, Errno(EACCES)));
    assert!(probe, "another error leaves the probe's retry");
}

// An O_CREAT open resolves its final name with `OpenCache::Probe`: a name the
// pathname cache missed reads absent with no filesystem pass, so the open
// relies on create_open returning EEXIST for an existing name before its
// permission check refuses, and then resolves again. Defect caught: a create
// that checks permission first would fail an O_CREAT open of an existing
// file in a directory the caller cannot write.
#[test]
fn probe_open_reads_a_missed_name_absent_and_create_reports_it_existing() {
    use crate::fs::native_namei::resolve_open_create_from;
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let kept = root.file(dir, b"kept");
    let cred = Credentials::kernel();
    // The directory's own name is cached; the file's is not (created
    // through the filesystem, not a walk).
    let _dir = walk(b"/d", &cred).unwrap();
    let before = root.passes();
    let probed = resolve_open_create_from(b"/d/kept", true, None, &cred).unwrap();
    assert!(matches!(probed.target, Target::Absent { .. }), "a missed final name reads absent");
    assert_eq!(root.passes(), before, "the probe asked the filesystem nothing");
    let refused = root.fs.create_open(dir, b"kept", crate::vfs::NodeKind::Regular,
        &|_| Err(Errno(EACCES as i32)), &mut |_| panic!("an existing name is not prepared"));
    assert_eq!(refused, Err(Errno(17)), "EEXIST before the permission check");
    assert_eq!(walk(b"/d/kept", &cred).unwrap().handle().map(|node| node.ino), Some(kept));
    let hit = resolve_open_create_from(b"/d/kept", true, None, &cred).unwrap();
    assert_eq!(hit.handle().map(|node| node.ino), Some(kept), "a cached name resolves as a lookup does");
}

// disk.walk's directory opens (docs/plans/walk-stat-2-20261208.md): a warm
// absolute directory open takes the cached prefix and probes the final name
// only, however deep the path, and a miss still leaves the cache unfilled.
#[test]
fn a_warm_directory_open_probes_only_its_final_name() {
    use crate::fs::native_namei::resolve_directory_open_from;
    use crate::vfs::path_cache::cost_test::{self, Event};
    let (_registry, root) = fixture();
    let mut dir = root.root;
    let mut path = String::new();
    for name in ["home", "sshtest", "bench", "walk", "target", "release", "deps", "pkg-0000"] {
        dir = root.dir(dir, name.as_bytes());
        path.push('/');
        path.push_str(name);
    }
    let cred = Credentials::kernel();
    drop(walk(path.as_bytes(), &cred).unwrap());
    let open = |path: &str| {
        let mut ino = None;
        let events = cost_test::capture(|| {
            let resolved = resolve_directory_open_from(path.as_bytes(), true, None, &cred).unwrap();
            ino = resolved.handle().map(|node| node.ino);
        });
        let count = |wanted: Event| events.iter().filter(|&&event| event == wanted).count();
        (ino, count(Event::NameLookupProbe), count(Event::BackendLookup), count(Event::Fill))
    };
    let _warm = open(&path);
    assert_eq!(open(&path), (Some(dir), 1, 0, 0), "warm open: one name probe, no backend lookup, no fill");

    // A name the cache has not seen is looked up and left unfilled.
    let cold = root.dir(dir, b"cold");
    let cold_path = format!("{path}/cold");
    for _ in 0..2 {
        let (ino, _, lookups, fills) = open(&cold_path);
        assert_eq!((ino, lookups, fills), (Some(cold), 1, 0), "cold final name stays unfilled");
    }
}

#[test]
fn held_directory_open_skips_ancestry_and_checks_mount_covers() {
    use crate::fs::native_namei::{lookup_held_directory, resolve_directory_open_from, Mount as MountId};
    let (_registry, root) = fixture();
    root.dir(root.root, b"home");
    mount::bind_home_if_unmounted();
    let home = mount::find_mount("/home").unwrap();
    let mut parent = root.root;
    for name in [b"one", b"two", b"tri", b"for", b"fiv", b"six"] {
        parent = root.dir(parent, name);
    }
    let child = root.dir(parent, b"child");
    let start = WorkingDir::Fs { mount: MountId(root.id), dir: root.fs.open(parent).unwrap() };
    let cred = Credentials::kernel();
    // Drive the same fallback as openat if the held lookup declines.
    let (ino, acquisitions) = mount::acquisition_test::count(|| {
        if let Some((node, mount, attrs)) = lookup_held_directory(b"child", &start, &cred) {
            assert_eq!(attrs.ino, child);
            assert_eq!(mount.0, root.id);
            node.ino
        } else {
            resolve_directory_open_from(b"child", true, Some(start.clone()), &cred)
                .unwrap().handle().unwrap().ino
        }
    });
    mount::unmount(home, true).unwrap();
    assert_eq!(ino, child);
    assert_eq!(acquisitions, 1, "a held-name open named its ancestors");

    root.dir(root.root, b"proc");
    let virtual_mount = mount::mount("/proc", "proc");
    let root_start = WorkingDir::Fs { mount: MountId(root.id), dir: root.fs.open(root.root).unwrap() };
    let before = root.passes();
    let declined = lookup_held_directory(b"proc", &root_start, &cred).is_none();
    let after = root.passes();
    mount::unmount(virtual_mount, true).unwrap();
    assert!(declined);
    assert_eq!(after, before, "a virtual cover should be checked before reading the backend");

    let cover = Mount::new(b"/one/two/tri/for/fiv/six/child", Some((root.id, child)), Some((root.id, parent)));
    assert!(lookup_held_directory(b"child", &start, &cred).is_none());
    let got = resolve_directory_open_from(b"child", true, Some(start), &cred).unwrap();
    assert_eq!(got.handle().unwrap().mount, cover.id);
}

/// An open of `..` takes the parent from the held directory itself, and leaves
/// the top of a mount, a covered parent, a removed directory, and a directory
/// that the caller may not search to the walk.
#[test]
fn held_directory_parent_is_the_one_the_walk_finds() {
    use crate::fs::native_namei::{lookup_held_directory, resolve_directory_open_from, Mount as MountId};
    let (_registry, root) = fixture();
    let above = root.dir(root.root, b"above");
    let old = root.dir(above, b"old");
    let new = root.dir(above, b"new");
    let dir = root.dir(old, b"dir");
    let at = |id: usize, ino| WorkingDir::Fs { mount: MountId(id), dir: root.fs.open(ino).unwrap() };
    let start = at(root.id, dir);
    let user = Credentials::user(2000, 0);
    let held = || lookup_held_directory(b"..", &start, &user).map(|(node, mount, attrs)| {
        assert_eq!((mount.0, attrs.ino), (root.id, node.ino));
        node.ino
    });
    let walked = |start: &WorkingDir| resolve_directory_open_from(b"..", true, Some(start.clone()), &user)
        .map(|resolved| resolved.handle().unwrap().ino);
    assert_eq!((held(), walked(&start)), (Some(old), Ok(old)));

    root.fs.rename(old, b"dir", new, b"moved", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    assert_eq!((held(), walked(&start)), (Some(new), Ok(new)));

    root.fs.setattr(dir, SetAttr { mode: Some(0o744), ..SetAttr::default() }).unwrap();
    assert_eq!((held(), walked(&start)), (None, Err(EACCES as u64)));
    root.fs.setattr(dir, SetAttr { mode: Some(0o755), ..SetAttr::default() }).unwrap();

    let source = root.dir(root.root, b"source");
    {
        let _cover = root.bind(b"/cover", source, new, above, MountFlags::default());
        assert_eq!(held(), None, "a covered parent");
    }
    {
        // `..` at the top of a bind mount is where the mount is, not the
        // parent that the directory has in its own filesystem.
        let bind = root.bind(b"/bind", dir, source, root.root, MountFlags::default());
        let top = at(bind.id, dir);
        assert!(lookup_held_directory(b"..", &top, &user).is_none());
        assert_eq!(walked(&top), Ok(root.root));
    }
    {
        // A directory held through a bind mount and moved out of its tree by
        // the original mount has no parent there. One moved within it has.
        let inner = root.dir(source, b"inner");
        let deep = root.dir(inner, b"deep");
        let child = root.dir(deep, b"child");
        let cover = root.dir(root.root, b"cover");
        let bind = root.bind(b"/view", source, cover, root.root, MountFlags::default());
        let below = at(bind.id, child);
        let held = || lookup_held_directory(b"..", &below, &user).map(|(node, mount, _)| (mount.0, node.ino));
        let rename = |from, old: &[u8], to, new: &[u8]| {
            root.fs.rename(from, old, to, new, RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
        };
        assert_eq!((held(), walked(&below)), (Some((bind.id, deep)), Ok(deep)));
        rename(deep, b"child", source, b"child");
        assert_eq!((held(), walked(&below)), (Some((bind.id, source)), Ok(source)));
        rename(source, b"child", deep, b"child");
        // The parent goes with its own parent, so it stays the parent.
        rename(source, b"inner", above, b"inner");
        assert_eq!((held(), walked(&below)), (None, Err(ENOENT as u64)));
        rename(deep, b"child", above, b"child");
        assert_eq!((held(), walked(&below)), (None, Err(ENOENT as u64)));
    }
    assert!(lookup_held_directory(b"..", &at(root.id, root.root), &user).is_none());

    let parent = root.fs.getattr(new).unwrap().attrs;
    root.fs.remove(new, b"moved", Remove { directory: true, expected: dir, owner: Kuid::ROOT, parent }).unwrap();
    assert_eq!(held(), None, "a removed directory");
    assert_eq!(walked(&start), Ok(new));
}

/// Two damaged directories that name each other as parent have no top. `..`
/// below them in a mount of a part of the filesystem ends with an error.
#[test]
fn held_directory_parent_ends_in_a_loop_of_parents() {
    use crate::fs::native_namei::{lookup_held_directory, resolve_directory_open_from, Mount as MountId};
    use crate::{syscall_errno::ENAMETOOLONG, tmpfs::Tmpfs, vfs::mount_request::TmpfsOptions};
    let (_registry, root) = fixture();
    let cover = root.dir(root.root, b"part");
    let id = mount::allocate_id().unwrap();
    let fs = Tmpfs::new(id, TmpfsOptions::default(), crate::statfs_support::BY_ROOT, false).unwrap();
    let dir = |parent, name: &[u8]| {
        fs.create(parent, name, NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) }).unwrap()
    };
    let part = dir(fs.root().unwrap(), b"part");
    let one = dir(part, b"one");
    let two = dir(one, b"two");
    let held = dir(two, b"held");
    mount::register(mount::MountPoint::new(
        id, b"/part".to_vec(), "tmpfs", MountFlags::default(), mount::Backend::Fs(fs.clone()),
        part, Some((root.id, cover)), Some((root.id, root.root)),
    ).unwrap()).unwrap();
    let start = WorkingDir::Fs { mount: MountId(id), dir: fs.open(held).unwrap() };
    let user = Credentials::user(2000, 0);
    let answers = || (
        lookup_held_directory(b"..", &start, &user).map(|(node, _, _)| node.ino),
        resolve_directory_open_from(b"..", true, Some(start.clone()), &user).map(|found| found.handle().unwrap().ino),
    );
    let whole = answers();
    fs.misplace(part, b"one", two);
    let looped = answers();
    drop(start);
    mount::unmount(id, true).unwrap();
    assert_eq!(whole, (Some(two), Ok(two)));
    assert_eq!(looped, (None, Err(ENAMETOOLONG as u64)));
}

#[test]
fn held_directory_open_retains_the_bind_mount_across_renames() {
    use crate::fs::native_namei::{working_dir, Mount as MountId};
    use crate::open_directory::{self, DirectoryOpen, O_RDONLY};
    let (_registry, root) = fixture();
    let source = root.dir(root.root, b"source");
    let alias = root.dir(root.root, b"alias");
    let ancestor = root.dir(source, b"ancestor");
    let parent = root.dir(ancestor, b"parent");
    let child = root.dir(parent, b"child");
    let flags = MountFlags { read_only: true, nosuid: true, nodev: true, noexec: true };
    let bound = root.bind(b"/alias", source, alias, root.root, flags);
    let cred = Credentials::kernel();
    let start = working_dir(&walk(b"/alias/ancestor/parent", &cred).unwrap()).unwrap();

    // Rename both held and ancestor directories after the mount view was read.
    let fs = root.fs.clone();
    mount::acquisition_test::after_views(1, Box::new(move || {
        fs.rename(source, b"ancestor", source, b"moved", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
        fs.rename(ancestor, b"parent", source, b"parent", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    }));
    let topology = crate::vfs::path_cache::topology();
    let result = open_directory::resolve(b"child", O_RDONLY, Some(start), &cred, topology);
    assert_eq!(mount::acquisition_test::views_left(), 0);
    assert!(matches!(result, Ok(DirectoryOpen::FromDescriptor { node, mount: MountId(id) })
        if node.ino == child && node.mount == root.id && id == bound.id && mount::flags_on(id) == Some(flags)));

    // The source and bind share a VNode. Only the descriptor's mount selects flags.
    let start = working_dir(&walk(b"/source/parent", &cred).unwrap()).unwrap();
    let result = open_directory::resolve(b"child", O_RDONLY, Some(start), &cred, topology);
    assert!(matches!(result, Ok(DirectoryOpen::FromDescriptor { mount: MountId(id), .. })
        if id == root.id && mount::flags_on(id) == Some(MountFlags::default())));
}

#[test]
fn held_directory_open_checks_covers_beyond_the_snapshot_capacity() {
    use crate::fs::native_namei::Mount as MountId;
    use crate::open_directory::{self, DirectoryOpen, O_RDONLY};
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"parent");
    let plain = root.dir(dir, b"plain");
    let source = root.dir(root.root, b"source");
    let flags = MountFlags { noexec: true, ..MountFlags::default() };
    let covers: Vec<_> = (0..17).map(|i| {
        let name = format!("child-{i}");
        let cover = root.dir(dir, name.as_bytes());
        root.bind(format!("/parent/{name}").as_bytes(), source, cover, dir, flags)
    }).collect();
    let start = WorkingDir::Fs { mount: MountId(root.id), dir: root.fs.open(dir).unwrap() };
    let cred = Credentials::kernel();
    let topology = crate::vfs::path_cache::topology();
    let open = |name: &[u8]| open_directory::resolve(name, O_RDONLY, Some(start.clone()), &cred, topology);
    assert!(matches!(open(b"plain"), Ok(DirectoryOpen::FromDescriptor { node, .. }) if node.ino == plain));
    let Ok(DirectoryOpen::Walked(covered)) = open(b"child-16") else { panic!("missed the cover beyond the snapshot"); };
    assert_eq!(covered.mount().unwrap().0, covers[16].id);
    assert_eq!(mount::flags_on(covered.mount().unwrap().0), Some(flags));
}

// mount(2), MS_RDONLY: no unlink path edits through a read-only mount, and
// each still edits the same file through a writable one.
#[test]
fn unlink_never_edits_through_a_read_only_mount() {
    use crate::fs::native_namei::{unlink_from, Mount as MountId, Target};
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"dir");
    let alias = root.dir(root.root, b"alias");
    let file = root.file(dir, b"file");
    let read_only = MountFlags { read_only: true, ..MountFlags::default() };
    let bound = root.bind(b"/alias", dir, alias, root.root, read_only);
    let cred = Credentials::kernel();
    let held = |mount| Some(WorkingDir::Fs { mount: MountId(mount), dir: root.fs.open(dir).unwrap() });
    let unlink = |path: &[u8], start| {
        unlink_from(path, start, &cred, &|parent, name| parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(())))
            .map(|rest| rest.map(|resolved| match resolved.target {
                Target::Inode { ino, .. } => ino,
                _ => panic!("not an inode"),
            }))
    };
    assert_eq!(unlink(b"/alias/file", None), Ok(Some(file)));
    assert_eq!(unlink(b"file", held(bound.id)), Ok(Some(file)));
    mount::set_flags(root.id, read_only).unwrap();
    assert_eq!(unlink(b"/dir/file", None), Ok(Some(file)));
    mount::set_flags(root.id, MountFlags::default()).unwrap();
    assert_eq!(unlink(b"file", held(root.id)), Ok(None));
}

// execve(2) ignores set-ID bits on a nosuid mount and refuses a noexec one. The
// mount is the one the walk entered, whatever its mount point was called when
// it was mounted.
#[test]
fn a_program_runs_under_the_flags_of_the_mount_the_walk_entered() {
    let (_registry, root) = fixture();
    let hard = MountFlags { nosuid: true, noexec: true, ..MountFlags::default() };
    let cred = Credentials::kernel();
    let source = root.dir(root.root, b"source");
    root.file(source, b"prog");
    let flags = |path: &[u8]| walk(path, &cred).unwrap().mount_flags();

    // The user who owns a directory above the mount point renames it.
    let above = root.dir(root.root, b"above");
    let point = root.dir(above, b"m");
    let _bound = root.bind(b"/above/m", source, point, above, hard);
    assert_eq!(flags(b"/above/m/prog"), Some(hard));
    root.fs.rename(root.root, b"above", root.root, b"renamed", RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    assert_eq!(flags(b"/renamed/m/prog"), Some(hard));

    // A mount on /a hides the mount on /a/x; its own directory x is not a mount.
    let a = root.dir(root.root, b"a");
    let x = root.dir(a, b"x");
    let _hidden = root.bind(b"/a/x", source, x, a, MountFlags::default());
    let over = root.dir(root.root, b"over");
    let inner = root.dir(over, b"x");
    root.file(inner, b"prog");
    let _cover = root.bind(b"/a", over, a, root.root, hard);
    assert_eq!(flags(b"/a/x/prog"), Some(hard));
}

#[test]
fn open_directory_keeps_its_bind_busy_until_last_close() {
    use crate::vfs::file::OpenFile;
    let (_registry, root) = fixture();
    let home = root.dir(root.root, b"home");
    let child = root.dir(home, b"user");
    let fs: Arc<dyn crate::vfs::FileSystem> = root.fs.clone();
    mount::set_source(&fs, b"/dev/test".to_vec());
    mount::bind_home_if_unmounted();
    let bind = mount::find_mount("/home").unwrap();
    assert_eq!(mount::bind_source(bind).unwrap().source, b"/dev/test", "a bind is of the same disk");
    let cred = Credentials::kernel();
    let resolved = walk(b"/home", &cred).unwrap();
    let node = resolved.handle().unwrap().clone();
    let id = resolved.mount().unwrap().0;
    assert_eq!(id, bind);
    assert_eq!(node.mount, root.id);
    let fd = crate::open_directory::prepare(OpenFile::new(node.filesystem.clone(), node), id).unwrap();
    drop(resolved);

    let duplicate = fd.clone();
    drop(fd);
    assert_eq!(mount::unmount(bind, false), Err(Errno(EBUSY)));
    let start = {
        let directory = duplicate.lock();
        assert_eq!((directory.inode_num, directory.position), (home, 0));
        WorkingDir::Fs {
            mount: crate::fs::native_namei::Mount(directory.namespace_mount),
            dir: directory.open.node.clone(),
        }
    };
    assert!(mount::fsid(bind).is_some());
    let got = resolve_from(b"user", true, Some(start), &cred).unwrap();
    assert_eq!(got.handle().unwrap().ino, child);
    drop(got);
    drop(duplicate);
    mount::unmount(bind, false).unwrap();
}

#[test]
fn held_directory_open_dispatch_keeps_access_flags_and_topology_checks() {
    use crate::fs::native_namei::Mount as MountId;
    use crate::open_directory::{self, DirectoryOpen, O_NOFOLLOW, O_RDONLY, O_RDWR, O_TRUNC};
    let (_registry, root) = fixture();
    let parent = root.dir(root.root, b"parent");
    let child = root.dir(parent, b"child");
    let link = root.fs.create(parent, b"link", NewNode::Symlink {
        attrs: InodeAttrs::new(0o777, 0, 0), target: b"child",
    }).unwrap();
    let start = WorkingDir::Fs { mount: MountId(root.id), dir: root.fs.open(parent).unwrap() };
    let cred = Credentials::user(2000, 0);
    let open = |name: &[u8], flags| {
        open_directory::resolve(name, flags, Some(start.clone()), &cred, crate::vfs::path_cache::topology())
    };
    for flags in [O_RDWR, O_TRUNC] {
        assert!(matches!(open(b"child", flags), Ok(DirectoryOpen::Walked(resolved))
            if resolved.handle().unwrap().ino == child));
    }
    assert!(matches!(open(b"child", O_NOFOLLOW), Ok(DirectoryOpen::FromDescriptor { node, .. }) if node.ino == child));
    for (flags, ino) in [(O_RDONLY, child), (O_NOFOLLOW, link)] {
        assert!(matches!(open(b"link", flags), Ok(DirectoryOpen::Walked(resolved))
            if resolved.handle().unwrap().ino == ino));
    }

    let chmod = |ino, mode| root.fs.setattr(ino, SetAttr { mode: Some(mode), ..SetAttr::default() }).unwrap();
    chmod(child, 0o111);
    let (result, acquisitions) = mount::acquisition_test::count(|| open(b"child", O_RDONLY));
    assert!(matches!(result, Err(error) if error == EACCES as u64));
    assert_eq!(acquisitions, 1, "child access failed after a full walk");
    const O_PATH: u32 = 0x200000;
    assert!(matches!(open(b"child", O_PATH), Ok(DirectoryOpen::FromDescriptor { node, .. }) if node.ino == child));
    chmod(child, 0o755);
    chmod(parent, 0o744);
    assert!(matches!(open(b"child", O_PATH), Err(error) if error == EACCES as u64));
    assert!(matches!(open(b"child", O_RDONLY), Err(error) if error == EACCES as u64));
    chmod(parent, 0o755);

    // Change the held mount after the fast lookup took its snapshot. The
    // syscall's resolver must discard that answer and walk under the new flags.
    let root_id = root.id;
    mount::acquisition_test::after_views(1, Box::new(move || mount::remount_read_only(root_id).unwrap()));
    let result = open(b"child", O_RDONLY);
    assert_eq!(mount::acquisition_test::views_left(), 0);
    assert!(matches!(result, Ok(DirectoryOpen::Walked(resolved))
        if mount::flags_on(resolved.mount().unwrap().0).unwrap().read_only));
}

// The stat tail (docs/plans/walk-stat-2-20261208.md): two files whose names
// share a set and bucket both stay cached while the set has a free way, and
// unlinking the one in the bucket's second way retires that binding.
// Other tests fill the same set of the one cache (crate::in_own_process).
#[test]
fn a_file_name_fill_keeps_a_colliding_file_name_in_a_free_way() {
    crate::in_own_process(module_path!(), "a_file_name_fill_keeps_a_colliding_file_name_in_a_free_way", a_fill_keeps_a_colliding_name);
}

fn a_fill_keeps_a_colliding_name() {
    use crate::vfs::path_cache::cost_test;
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let cache = root.fs.pathname_cache(dir).unwrap();
    let location = |name: &str| cost_test::name_location(cache, dir, name.as_bytes());
    let first = String::from("file-0");
    let second = (1..4_000_000)
        .map(|i| format!("file-{i}"))
        .find(|name| location(name) == location(&first))
        .unwrap();
    let inos = [root.file(dir, first.as_bytes()), root.file(dir, second.as_bytes())];
    let cred = Credentials::kernel();
    drop(walk(b"/d", &cred).unwrap());
    for name in [&first, &second] {
        drop(walk(format!("/d/{name}").as_bytes(), &cred).unwrap());
    }
    for (name, ino) in [&first, &second].into_iter().zip(inos) {
        let hit = cached_stat(format!("/d/{name}").as_bytes(), &cred);
        assert_eq!(hit.map(|(_, attrs)| attrs.ino), Some(ino), "{name} after both fills");
    }

    // A handle keeps the unlinked inode, and a getattr refills its
    // attributes: a binding the unlink left would now answer a stat.
    let held = walk(format!("/d/{second}").as_bytes(), &cred).unwrap();
    root.remove(dir, second.as_bytes(), inos[1], false);
    assert_eq!(root.fs.getattr(inos[1]).unwrap().nlink, 0);
    assert!(cached_stat(format!("/d/{second}").as_bytes(), &cred).is_none(), "unlinked name");
    assert_eq!(stat(format!("/d/{second}").as_bytes(), &cred), Err(ENOENT as u64));
    assert_eq!(cached_stat(format!("/d/{first}").as_bytes(), &cred).map(|(_, attrs)| attrs.ino), Some(inos[0]));
    drop(held);
}

/// A file whose name shares a set and bucket with a directory's is cached
/// beside it: neither name's walk drops the other's. Without its binding,
/// each stat of such a file asked its mount.
#[test]
fn a_file_name_stays_cached_beside_a_colliding_directory_name() {
    crate::in_own_process(module_path!(), "a_file_name_stays_cached_beside_a_colliding_directory_name", a_name_stays_beside_a_directory);
}

fn a_name_stays_beside_a_directory() {
    use crate::vfs::path_cache::cost_test;
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let cache = root.fs.pathname_cache(dir).unwrap();
    let location = |name: &str| cost_test::name_location(cache, dir, name.as_bytes());
    let below = String::from("name-0");
    let mut files = (1..8_000_000).map(|i| format!("name-{i}")).filter(|name| location(name) == location(&below));
    let inos = [root.dir(dir, below.as_bytes()), 0, 0];
    let names = [below.clone(), files.next().unwrap(), files.next().unwrap()];
    let inos = [inos[0], root.file(dir, names[1].as_bytes()), root.file(dir, names[2].as_bytes())];
    let cred = Credentials::kernel();
    let path = |at: usize| format!("/d/{}", names[at]).into_bytes();
    let cached = |at: usize| cached_stat(&path(at), &cred).map(|(_, attrs)| attrs.ino) == Some(inos[at]);
    drop(walk(b"/d", &cred).unwrap());
    for file in [1, 2] {
        for at in [0, file] {
            drop(walk(&path(at), &cred).unwrap());
        }
        assert!(cached(0) && cached(file), "after the walk of file {file}");
    }
    // The bucket's second way goes with its name, and the directory's stays.
    root.remove(dir, names[2].as_bytes(), inos[2], false);
    assert!(cached(0) && !cached(2));
    root.remove(dir, names[0].as_bytes(), inos[0], true);
    assert!(!cached(0));
}

// #3632 review: a file kept in a bucket's second way (above) must not be
// overwritten by a later directory fill in that bucket. Files A, B and C and
// directories D and E share one bucket; X is a directory elsewhere in the
// set. After X, A, B, D and C fill, the bucket holds D in its first way and
// C in its second, so E's fill must reuse C's way, or C's index entry is
// lost and a later reuse of C's way unindexes E's pin: the cache's own pin
// then outlives E's removal, which `Mount::remove` checks.
#[test]
fn a_directory_fill_reuses_a_file_in_its_bucket_second_way() {
    use crate::vfs::path_cache::cost_test;
    let (_registry, root) = fixture();
    let dir = root.dir(root.root, b"d");
    let cache = root.fs.pathname_cache(dir).unwrap();
    let location = |name: &str| cost_test::name_location(cache, dir, name.as_bytes());
    let root_cache = root.fs.pathname_cache(root.root).unwrap();
    let dir_set = cost_test::name_location(root_cache, root.root, b"d").0;

    let target = location("n-0");
    assert_ne!(target.0, dir_set, "choose another directory name");
    let mut same = Vec::new();
    let mut others = Vec::new();
    let mut buckets = vec![target.1];
    for i in 1..20_000_000u64 {
        let name = format!("n-{i}");
        let (set, bucket) = location(&name);
        if set != target.0 {
            continue;
        }
        if bucket == target.1 && same.len() < 4 {
            same.push(name);
        } else if !buckets.contains(&bucket) && others.len() < 26 {
            buckets.push(bucket);
            others.push(name);
        }
        if same.len() == 4 && others.len() == 26 {
            break;
        }
    }
    let a = String::from("n-0");
    let [b, c, dir_d, dir_e] = <[String; 4]>::try_from(same).unwrap();
    let dir_x = others.remove(0);

    root.dir(dir, dir_x.as_bytes());
    for name in [&a, &b, &c] {
        root.file(dir, name.as_bytes());
    }
    root.dir(dir, dir_d.as_bytes());
    let e = root.dir(dir, dir_e.as_bytes());
    for name in &others {
        root.file(dir, name.as_bytes());
    }

    let cred = Credentials::kernel();
    let fill = |name: &str| drop(walk(format!("/d/{name}").as_bytes(), &cred).unwrap());
    drop(walk(b"/d", &cred).unwrap());
    for name in [&dir_x, &a, &b, &dir_d, &c, &dir_e] {
        fill(name);
    }
    // Files elsewhere in the set until the round-robin reuses C's way.
    for name in &others {
        fill(name);
    }
    root.remove(dir, dir_e.as_bytes(), e, true);
}

/// mount(2): ENOENT for a target that rmdir(2) removes after the walk found it
/// and before the mount claims it. BreenFS keeps no directory that only a walk
/// holds, and tmpfs keeps its inode with no links.
#[test]
fn a_mount_target_removed_after_its_walk_is_enoent() {
    use crate::{mount_ops::claim_cover, tmpfs::Tmpfs, vfs::mount_request::TmpfsOptions};
    let (_registry, root) = fixture();
    let cover = root.dir(root.root, b"tmp");
    let id = mount::allocate_id().unwrap();
    let tmpfs = Tmpfs::new(id, TmpfsOptions::default(), crate::statfs_support::BY_ROOT, false).unwrap();
    mount::register(mount::MountPoint::new(
        id, b"/tmp".to_vec(), "tmpfs", MountFlags::default(), mount::Backend::Fs(tmpfs.clone()),
        tmpfs.root().unwrap(), Some((root.id, cover)), Some((root.id, root.root)),
    ).unwrap()).unwrap();
    let cred = Credentials::kernel();
    let on: [(usize, Arc<dyn FileSystem>, &[u8]); 2] = [(root.id, root.fs.clone(), b"/point"), (id, tmpfs, b"/tmp/point")];
    let results = on.map(|(mount, fs, path)| {
        let dir = fs.root().unwrap();
        let attrs = InodeAttrs::new(0o755, 0, 0);
        let ino = fs.create(dir, b"point", NewNode::Directory { attrs }).unwrap();
        let point = walk(path, &cred).unwrap();
        assert_eq!(claim_cover(&point).map(|(cover, _)| cover), Ok((mount, ino)));
        let parent = fs.getattr(dir).unwrap().attrs;
        fs.remove(dir, b"point", Remove { directory: true, expected: ino, owner: Kuid::ROOT, parent }).unwrap();
        claim_cover(&point).map(|(cover, _)| cover)
    });
    mount::unmount(id, true).unwrap();
    assert_eq!(results, [Err(ENOENT as u64); 2]);
}
