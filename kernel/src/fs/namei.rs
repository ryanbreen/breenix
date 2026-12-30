//! Pathname resolution.
//!
//! Every pathname-taking syscall resolves its pathname here, once, and acts on
//! the result. The walk keeps the stack of physical directories it has entered:
//! a symlink component is expanded in place before any later component is
//! applied, so a `..` after it leaves the directory the link names, not the one
//! the text names. The pathname a resolution reports is that physical stack,
//! with no symlink, `.` or `..` component.
//!
//! A walk pins each inode through the filesystem interface before releasing
//! lookup exclusion. Frames retain those pins while the walk uses them. A
//! terminal attribute lookup can copy a validated snapshot without a pin.
//! A walk takes a counted use of a mount when it steps onto it, before it asks that
//! filesystem anything, and has that one until it steps onto another mount
//! (`namespace_walk::Standing`). It gives the last one to the answer (`Resolved::on`), so no
//! unmount takes the mount away while a call acts on it. An answer from the pathname
//! cache alone (`cached_stat_from`) asks no filesystem, and has no use.
//! Namespace edits retain the entry's parent for the calling operation.
//!
//! The working directory is a directory, not a string: a filesystem directory is
//! held by a VNode, and its pathname is derived from the directory
//! itself, by walking `..` entries, whenever it is needed. A rename of the
//! directory or of an ancestor is therefore seen at once, and the handle keeps
//! the directory's inode from being reused while it is anyone's working
//! directory. rmdir can still remove it: `.` and `..` lead from a removed
//! directory as before, and looking up any other name there is ENOENT.
//!
//! A process's root directory is `/` unless it has called chroot: then an
//! absolute pathname, and an absolute symlink target, start from that
//! directory, and `..` there stays there. The root is held as the working
//! directory is, and travels with it: `CLONE_FS` threads share both, fork
//! copies both. The caller's credentials say whether it has a root of its own
//! (`Credentials::chrooted`). For any other caller the root is `/`, and a walk
//! does not look it up.
//!
//! The root filesystem holds `/`. The home filesystem is entered at
//! `/home` when mounted. devfs and procfs are entered at `/dev` and `/proc`,
//! and each name below their mount points is checked against the entries they
//! hold. procfs's links (`/proc/self`, `/proc/<pid>/exe`) are expanded as
//! symlinks are.
//!
//! `/` is the root of the caller's mount namespace (`Credentials::space`). A
//! descriptor, or a `/proc/<pid>` link, can lead a walk into a directory of
//! another one. Its mounts have ids of their own, so the walk goes on there,
//! asks the live mount table (`mounts::Here`), and stops `..` at that
//! namespace's root; an absolute symlink leads back to the caller's root. A
//! process that has called chroot is not led out of its root this way: ENOENT.
//!
//! Wherever devfs, procfs, or sysfs is mounted, its entries are looked up, here
//! and by the callers, by their names from `/dev`, `/proc`, and `/sys`. The
//! stack keeps the names the walk took, so `..` and getcwd follow those, and a
//! directory held there keeps the mount it was entered through. The absolute
//! links those filesystems hold, such as `/dev/fd`, start at the caller's root
//! as any symlink's target does.

use crate::fs::vfs::{mount as mounts, mount_table::MountPin};
use crate::fs::vfs::{path_cache, FileSystem, NodeAttrs, NodeKind, VNode};
use super::permissions::resolve;
use crate::syscall::errno::{EIO, ELOOP, ENAMETOOLONG, ENOENT, ENOTDIR, EXDEV};
use alloc::borrow::Cow;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::mem::MaybeUninit;

#[path = "path_bytes.rs"]
mod path_bytes;
#[path = "namespace_walk.rs"]
mod namespace_walk;
#[path = "path_prefix.rs"]
mod path_prefix;
pub(crate) use namespace_walk::{renaming, renaming_served};
use namespace_walk::{
    ancestry, crossing, GONE, namespace_root, own_name, places, show_names, Standing, stay_below, top, virtual_mount,
    virtual_text,
};
use path_bytes::{copy_bytes, is_root, join, push_components, push_link_components, relative_path, text_path};
pub use path_bytes::{NAME_MAX, PATH_MAX};

/// Symlinks one resolution may expand before it fails with ELOOP (Linux).
pub const MAX_SYMLINKS: u32 = 40;

/// A filesystem entry in the unified mount table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mount(pub usize);

impl Mount {
    /// The root mount of mount namespace `space`.
    pub fn root(space: usize) -> Self {
        Self(mounts::root_of(space).map_or(usize::MAX, |(mount, _)| mount))
    }
    pub fn root_inode(self) -> u64 {
        mounts::root_inode(self.0).unwrap_or(0)
    }
}

/// What a resolved pathname names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// An existing filesystem inode. A final symlink is reported as itself only when
    /// the resolution did not follow it.
    Inode {
        mount: Mount,
        ino: u64,
        file_type: NodeKind,
    },
    /// The final component names nothing; `parent` is the existing directory
    /// it would be created in.
    Absent { mount: Mount, parent: u64 },
    /// A pathname at or below `/dev` or `/proc`.
    Virtual,
    /// A daemon node; node 0 is an absent final name in `parent`.
    User { mount: u64, node: u64, parent: Option<u64> },
}

/// What the last component of a pathname was, once the links it ends in have
/// been expanded. Only a `Name` is an entry of a directory that a caller can
/// create, remove, or rename; POSIX gives the others errors of their own
/// (rmdir and rename: EINVAL for a final dot).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinalPart {
    /// An ordinary name, looked up in the directory before it.
    Name,
    /// `.`, or a link of procfs that leads to a directory itself rather than
    /// to a pathname: the walk stands in the directory, and looked up no name
    /// to get there.
    SelfDir,
    /// `..`.
    ParentDir,
    /// No component at all: `/`, or a link whose target is `/`.
    RootDir,
}

/// The result of resolving a pathname.
#[derive(Debug)]
pub struct Resolved<P = String> {
    /// The physical absolute pathname of the target: no symlink, `.` or `..`
    /// component, except a final symlink the resolution did not follow. As
    /// text, bytes that are not UTF-8 read as U+FFFD (`text_path`).
    pub path: P,
    pub target: Target,
    pub final_part: FinalPart,
    /// The pathname ended in `/`, or its final symlink's target did, so its
    /// final component must be a directory.
    pub trailing_slash: bool,
    /// The final virtual component was absent during the namespace walk.
    pub virtual_absent: bool,
    /// The native inode's device identity and metadata snapshot.
    pub terminal_attrs: Option<(usize, NodeAttrs)>,
    /// For a lookup, the target inode, or for an absent target the directory
    /// it would be created in: held from the walk step that found it, so its
    /// inode is not reclaimed and its number reused while this lives.
    pin: Option<Arc<VNode>>,
    /// For a rename, the directory holding the final entry, held so the
    /// entry is looked up again in the directory the walk found.
    entry_dir: Option<Arc<VNode>>,
    /// What a followed `/proc/<pid>` link, or a bind of a namespace file,
    /// names.
    pub(crate) held: Option<crate::fs::procfs::HeldFd>,
    /// For a virtual target, the mount whose root it is.
    pub(crate) entered: Option<usize>,
    /// For a virtual target, the mount it was reached through.
    pub(crate) virtual_mount: Option<usize>,
    /// The mount and inode of `/` in the caller's mount namespace.
    namespace_root: (usize, u64),
    /// For a native target, or an absent name, the inode of the directory that has
    /// the name; 0 for the root of a mount.
    pub(crate) parent: u64,
    /// The use of the mount of `target`. None for a virtual filesystem, and for a followed
    /// descriptor, which has its own (`held`).
    on: Option<MountPin>,
}

impl Resolved {
    /// The final component of the physical pathname.
    pub fn final_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or("")
    }
}

impl Resolved<Vec<u8>> {
    /// The exact final directory-entry name, including bytes outside UTF-8.
    pub fn final_name(&self) -> &[u8] {
        self.path.rsplit(|byte| *byte == b'/').next().unwrap_or(&[])
    }

    /// An exact text view for the virtual namespace, without replacement decoding.
    pub fn virtual_path(&self) -> Option<&str> {
        if self.target == Target::Virtual { core::str::from_utf8(&self.path).ok() } else { None }
    }
}

impl<P: AsRef<[u8]>> Resolved<P> {
    /// The filesystem that holds the target, if any.
    pub fn mount(&self) -> Option<Mount> {
        match self.target {
            Target::Inode { mount, .. } | Target::Absent { mount, .. } => Some(mount),
            Target::Virtual | Target::User { .. } => None,
        }
    }

    /// The filesystem of a native target, as its VNodes name it.
    pub(crate) fn device(&self) -> Option<usize> {
        let held = self.pin.as_ref().or(self.entry_dir.as_ref()).map(|node| node.mount);
        self.terminal_attrs.map(|(device, _)| device).or(held)
    }

    /// The flags of the mount the walk entered, or of the mount a followed
    /// `/proc/<pid>/fd` link's file was opened through, while that mount
    /// is in the table. The pathname cannot stand in for the mount: a rename above a
    /// mount point changes it, and a mount can be hidden below another.
    pub fn mount_flags(&self) -> Option<mounts::MountFlags> {
        match &self.held {
            Some(fd) => Some(fd.mount_flags()),
            None => mounts::flags_on(self.mount()?.0),
        }
    }

    /// `mount_flags` for an exec in mount namespace `space`. A program is run
    /// without its set-ID bits when the mount it is reached through is not one
    /// of that namespace's, as if that mount were nosuid: whoever arranged those
    /// mounts did not arrange the files this namespace's programs trust.
    pub(crate) fn exec_flags(&self, space: usize) -> Option<mounts::MountFlags> {
        let held = self.held.as_ref().and_then(|fd| fd.mount()).map(|mount| mount.id());
        let mount = held.or(self.mount().map(|mount| mount.0));
        let mut flags = self.mount_flags()?;
        flags.nosuid |= mount.and_then(mounts::space_of) != Some(space);
        Some(flags)
    }

    /// Whether the last component names nothing, in whichever filesystem.
    pub fn is_absent(&self) -> bool {
        self.virtual_absent || matches!(self.target, Target::Absent { .. } | Target::User { node: 0, .. })
    }

    /// Whether the target is the root of a filesystem: `/`, `/home`, `/dev`
    /// or `/proc`.
    pub fn is_mount_point(&self) -> bool {
        self.entered.is_some() || namespace_walk::is_mount_point(self.target, self.path.as_ref())
    }

}

impl<P> Resolved<P> {
    /// The handle a lookup holds on an existing filesystem target.
    pub fn handle(&self) -> Option<&Arc<VNode>> {
        match self.target {
            Target::Inode { .. } => self.pin.as_ref(),
            _ => None,
        }
    }

    /// The parent held by a lookup of an absent final name. This is distinct
    /// from handle(), whose callers require an existing target inode.
    pub fn lookup_parent(&self) -> Option<&Arc<VNode>> {
        match self.target {
            Target::Absent { .. } => self.pin.as_ref(),
            _ => None,
        }
    }

    /// The directory a rename resolution holds for its final name.
    pub fn entry_dir(&self) -> Option<&Arc<VNode>> {
        self.entry_dir.as_ref()
    }

    /// The use of the mount, for who keeps less than this, or keeps this for longer: a mount
    /// is what keeps the one below it, and not the name it was mounted by (`mount_ops`).
    pub(crate) fn take_use(&mut self) -> Option<MountPin> {
        self.on.take()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    Fs(Mount, u64),
    User(u64, u64),
    /// A name of a virtual filesystem. At its mount, that mount and the
    /// pathname its entries are looked up by.
    Virtual(Option<(usize, &'static str)>),
    /// A namespace file's mount.
    Object(usize),
}

type Frame<'a> = path_bytes::Frame<'a, Node, Option<Arc<VNode>>>;

fn entered_node(entered: mounts::Entered) -> Node {
    match entered {
        mounts::Entered::Fs(id, ino) => Node::Fs(Mount(id), ino),
        mounts::Entered::User(id, ino) => Node::User(id, ino),
        mounts::Entered::Virtual(id, name) => Node::Virtual(Some((id, name))),
        // `crossing` waits for one that ends. No walk is in it: it would hold the mount.
        mounts::Entered::Object(id) | mounts::Entered::Ending(id) => Node::Object(id),
    }
}

fn copy_frames<'a>(frames: &[Frame<'_>]) -> Result<Vec<Frame<'a>>, u64> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(frames.len()).map_err(|_| 12u64)?;
    for frame in frames {
        copy.push(Frame { name: Cow::Owned(copy_bytes(&frame.name)?), node: frame.node, pin: frame.pin.clone() });
    }
    Ok(copy)
}

fn copy_string(text: &str) -> Result<String, u64> {
    let mut copy = String::new();
    copy.try_reserve_exact(text.len()).map_err(|_| 12u64)?;
    copy.push_str(text);
    Ok(copy)
}

/// Validate a live directory without retaining a backend guard.
fn directory(node: &VNode) -> Result<NodeAttrs, u64> {
    live_directory(node.filesystem.getattr(node.ino)?)
}

fn live_directory(attrs: NodeAttrs) -> Result<NodeAttrs, u64> {
    let attrs = any_directory(attrs)?;
    if attrs.nlink == 0 { return Err(ENOENT as u64); }
    Ok(attrs)
}

/// A directory, removed or not: one that a process holds is still a place to
/// be in, and `.` and `..` still lead from it.
fn any_directory(attrs: NodeAttrs) -> Result<NodeAttrs, u64> {
    if attrs.kind != NodeKind::Directory { return Err(ENOTDIR as u64); }
    Ok(attrs)
}

fn walk_node(
    view: &mounts::NamespaceView,
    frame: Option<&Frame<'_>>,
    mount: Mount,
    ino: u64,
    component_attrs: Option<NodeAttrs>,
    cache: path_cache::OpenCache,
) -> Result<(Arc<VNode>, NodeAttrs), u64> {
    if ino == GONE { return Err(ENOENT as u64); }
    if let Some(node) = frame.and_then(|frame| frame.pin.clone()) {
        let attrs = match component_attrs {
            Some(attrs) => attrs,
            None => cache.attrs(node.filesystem.as_ref(), node.ino)?,
        };
        return Ok((node, attrs));
    }
    let fs = view.filesystem(mount.0)?;
    Ok(path_cache::open_anchor(fs.as_ref(), ino, cache)?)
}

/// Whether a devfs or procfs pathname names a directory (`Some(true)`),
/// another entry (`Some(false)`) or nothing.
fn virtual_entry(path: &str) -> Option<bool> {
    if let Some(entry) = crate::ipc::mqueue::dev::virtual_entry(path) {
        return entry;
    }
    if let Some(entry) = crate::ipc::shmem::virtual_entry(path) {
        return entry;
    }
    if path == "/dev"
        || path == "/proc"
        || crate::fs::devfs::entries::folder(path).is_some()
        || path == "/dev/pts"
        || path == "/dev/shm"
        || path == "/dev/mqueue"
    {
        return Some(true);
    }
    if let Some(pty) = path.strip_prefix("/dev/pts/") {
        return crate::fs::devptsfs::lookup(pty).map(|_| false);
    }
    if let Some(node) = crate::fs::procfs::bus::lookup(path) {
        return Some(node.directory());
    }
    if let Some(device) = path.strip_prefix("/dev/") {
        if crate::fs::devfs::links::lookup(path).is_some() { return Some(false); }
        return crate::fs::devfs::lookup(device).map(|_| false);
    }
    crate::fs::procfs::lookup_by_path(path).map(|entry| entry.entry_type.is_directory())
}

/// How a resolution treats its final component.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Look the target up: a final symlink is followed when `follow` is set
    /// or the pathname ends in `/`. The result holds the target. With
    /// `probe` (an O_CREAT open), a final name the pathname cache does not
    /// hold, in a directory it caches, is reported absent without a
    /// filesystem lookup: the open's create rechecks the name.
    Lookup { follow: bool, probe: bool },
    /// Preserve the pin and permission checks without filling the pathname cache.
    OpenDirectory { follow: bool },
    /// As Lookup, returning the terminal metadata snapshot instead of a pin.
    Attributes { follow: bool },
    /// Act on the directory entry itself (unlink, rmdir): a final symlink
    /// is never followed, and a trailing `/` requires the entry itself to be
    /// a directory.
    Entry,
    /// As `Entry`, for rename, and the result holds the directory the final
    /// name is in.
    Rename,
    /// Create the final name (mkdir, symlink, link, mknod): a final symlink,
    /// dangling or not, is an existing name, whatever follows it.
    Create,
}

impl Mode {
    fn uses_terminal_attrs(self) -> bool {
        matches!(self, Self::Attributes { .. } | Self::Entry | Self::Create)
    }

    fn open_cache(self) -> path_cache::OpenCache {
        match self {
            Self::OpenDirectory { .. } => path_cache::OpenCache::ExistingOnly,
            _ => path_cache::OpenCache::Fill,
        }
    }
}

/// Resolve `path` from the calling process's working directory (or `/` when
/// the caller has no process). `follow` says whether a final symlink is
/// followed; symlinks in every earlier component always are, and so is a
/// final one when the pathname ends in `/`.
pub fn resolve(path: &str, follow: bool) -> Result<Resolved, u64> {
    walk(path, Mode::Lookup { follow, probe: false })
}

/// Resolve `path` to the directory entry an unlink, rmdir or rename acts on.
/// A final symlink is not followed, and a pathname ending in `/` fails with
/// ENOTDIR unless that entry is a directory.
pub fn resolve_entry(path: &str) -> Result<Resolved, u64> {
    walk(path, Mode::Entry)
}

/// Resolve `path` to the directory entry a rename acts on, as
/// `resolve_entry` does, holding the directory the final name is in.
pub fn resolve_rename(path: &str) -> Result<Resolved, u64> {
    walk(path, Mode::Rename)
}

/// Resolve `path` to the name a mkdir, symlink, link or mknod creates. A
/// final symlink is not followed, even when the pathname ends in `/`.
pub fn resolve_create(path: &str) -> Result<Resolved, u64> {
    walk(path, Mode::Create)
}

/// Resolve with the caller's chosen credentials (access uses real IDs) and
/// optionally a directory descriptor, using the same component walk.
pub(crate) fn resolve_from(
    path: &[u8],
    follow: bool,
    start: Option<WorkingDir>,
    cred: &super::permissions::Credentials,
) -> Result<Resolved<Vec<u8>>, u64> {
    walk_bytes(path, Mode::Lookup { follow, probe: false }, start, cred)
}

/// `resolve_from` for an O_CREAT open without O_EXCL: a final name missing
/// from the pathname cache resolves as absent without the filesystem's
/// lookup (`Mode::Lookup`'s `probe`). An absent result is therefore
/// unverified: the caller creates under the filesystem's exclusion, and on
/// EEXIST resolves again with `resolve_from`.
pub(crate) fn resolve_open_create_from(
    path: &[u8],
    follow: bool,
    start: Option<WorkingDir>,
    cred: &super::permissions::Credentials,
) -> Result<Resolved<Vec<u8>>, u64> {
    walk_bytes(path, Mode::Lookup { follow, probe: true }, start, cred)
}

/// What the descriptor `held` leads to, as a walk of its link in
/// /proc/self/fd finds it.
pub(crate) fn resolve_descriptor(
    held: crate::fs::procfs::HeldFd,
    cred: &super::permissions::Credentials,
) -> Result<Resolved<Vec<u8>>, u64> {
    let namespace_root = mounts::root_of(cred.space).ok_or(ENOENT as u64)?;
    let mut found = Resolved {
        path: Vec::new(),
        target: Target::Virtual,
        final_part: FinalPart::Name,
        trailing_slash: false,
        virtual_absent: false,
        terminal_attrs: None,
        pin: None,
        entry_dir: None,
        held: None,
        entered: None,
        virtual_mount: None,
        namespace_root,
        parent: 0,
        on: None,
    };
    if let Some((mount, node)) = crate::fs::procfs::held_node(&held) {
        let attrs = node.filesystem.getattr(node.ino)?;
        found.target = Target::Inode { mount: Mount(mount), ino: node.ino, file_type: attrs.kind };
        found.terminal_attrs = Some((node.mount, attrs));
        found.pin = Some(node);
    }
    found.held = Some(held);
    Ok(found)
}

pub(crate) fn resolve_directory_open_from(
    path: &[u8],
    follow: bool,
    start: Option<WorkingDir>,
    cred: &super::permissions::Credentials,
) -> Result<Resolved<Vec<u8>>, u64> {
    walk_bytes(path, Mode::OpenDirectory { follow }, start, cred)
}

/// A held directory in which one ordinary name may be looked up without the
/// physical path that leads to it, or the caller's root, which only `..` and
/// links ask for: the caller may search the directory, and no
/// virtual filesystem is mounted at the name. The caller still asks the mount
/// view about the inode it finds. Everything else needs the full walk.
#[inline(always)] // Its result is large to copy, and each caller is on a short path.
fn search_held<'a>(
    name: &[u8],
    start: &'a WorkingDir,
    cred: &super::permissions::Credentials,
    policy: path_cache::OpenCache,
) -> Option<(Mount, &'a Arc<VNode>, mounts::HeldDirectoryMount)> {
    let WorkingDir::Fs { mount, dir } = start else { return None };
    if name.is_empty() || name.len() > NAME_MAX
        || name.contains(&b'/') || matches!(name, b"." | b"..")
    {
        return None;
    }
    let mount_view = mounts::held_directory_mount((mount.0, dir.ino), name)?;
    let parent = live_directory(policy.attrs(dir.filesystem.as_ref(), dir.ino).ok()?).ok()?;
    cred.may(parent.attrs, 1).then_some((*mount, dir, mount_view))
}

/// Open a native directory by one ordinary name relative to a held directory.
/// This lookup needs the parent for search permission, but no physical path.
/// Links, mounts and names that need a full walk fall back to that walk.
pub(crate) fn lookup_held_directory(
    name: &[u8],
    start: &WorkingDir,
    cred: &super::permissions::Credentials,
) -> Option<(Arc<VNode>, Mount, NodeAttrs)> {
    if name == b".." {
        return held_parent(start, cred);
    }
    let policy = path_cache::OpenCache::ExistingOnly;
    let (mount, dir, mount_view) = search_held(name, start, cred, policy)?;
    let (node, attrs) = path_cache::lookup_open_with(dir, name, policy).ok()??;
    if attrs.kind != NodeKind::Directory || mount_view.covers_child((mount.0, node.ino)) {
        return None;
    }
    Some((node, mount, attrs))
}

/// The directory that holds a held directory, which its own inode names. The
/// top of a mount, a directory that a rename took out of a bind mount's tree,
/// a removed one, and a parent that a mount covers are left to the full walk,
/// which knows what lies above them, and so is every `..` of a caller with a
/// root of its own, which may be where it ends.
fn held_parent(
    start: &WorkingDir,
    cred: &super::permissions::Credentials,
) -> Option<(Arc<VNode>, Mount, NodeAttrs)> {
    let WorkingDir::Fs { mount, dir } = start else { return None };
    let (_on, top) = mounts::pin_root(mount.0).ok()?;
    if cred.chrooted || top == dir.ino {
        return None;
    }
    let policy = path_cache::OpenCache::ExistingOnly;
    let fs = &dir.filesystem;
    let above = fs.parent(dir.ino).ok()?;
    let mount_view = mounts::held_directory_mount((mount.0, above), b"")?;
    let node = fs.open(above).ok()?;
    let attrs = live_directory(policy.attrs(fs.as_ref(), above).ok()?).ok()?;
    // Read after the parent is held: a directory that is still there and still
    // in it was not moved or removed meanwhile, and its number was not reused.
    let held = live_directory(policy.attrs(fs.as_ref(), dir.ino).ok()?).ok()?;
    if !cred.may(held.attrs, 1) || fs.parent(dir.ino).ok()? != above
        || !is_beneath(fs.as_ref(), top, above)?
        || mount_view.covers_child((mount.0, above))
    {
        return None;
    }
    Some((node, *mount, attrs))
}

/// Whether directory `ino` is `top` or lies below it. Everything lies below the
/// top of its filesystem. A bind mount can show less, and a rename through
/// another mount can take a directory that is held through it out of its tree.
/// Parents that form a loop, as damage can leave them, have no top. So the climb
/// gives up after as many steps as a pathname can name, and leaves the error to
/// the full walk, which has the same limit.
fn is_beneath(fs: &dyn FileSystem, top: u64, mut ino: u64) -> Option<bool> {
    if fs.root().ok()? == top {
        return Some(true);
    }
    for _ in 0..PATH_MAX / 2 {
        if ino == top {
            return Some(true);
        }
        let above = fs.parent(ino).ok()?;
        if above == ino {
            return Some(false);
        }
        ino = above;
    }
    None
}

/// The attributes of one ordinary name in a held directory, as
/// `lookup_held_directory` finds a directory. A symlink to follow, a name that
/// is not there, and a mount on the name are left to the full walk.
fn stat_held<'a>(
    name: &[u8],
    follow: bool,
    start: &WorkingDir,
    cred: &super::permissions::Credentials,
    room: &'a mut MaybeUninit<NodeAttrs>,
) -> Option<(usize, &'a NodeAttrs)> {
    let topology = path_cache::topology();
    let (mount, dir, mount_view) = search_held(name, start, cred, path_cache::OpenCache::Fill)?;
    let (node, attrs) = path_cache::lookup_terminal(dir, name, follow).ok()??;
    if (follow && attrs.kind == NodeKind::Symlink) || mount_view.covers_child((mount.0, attrs.ino))
        || path_cache::topology() != topology
    {
        return None;
    }
    Some((node.map_or(dir.mount, |node| node.mount), room.write(attrs)))
}

pub(crate) fn resolve_attrs_from(
    path: &[u8],
    follow: bool,
    start: Option<WorkingDir>,
    cred: &super::permissions::Credentials,
) -> Result<Resolved<Vec<u8>>, u64> {
    walk_bytes(path, Mode::Attributes { follow }, start, cred)
}

/// Resolve simple paths from a cached root directory, and one name in a held
/// directory, without allocating a physical pathname. The full walk handles
/// ancestry, links and crossings. The attributes that it finds are in `room`.
pub(crate) fn cached_stat_from<'a>(
    path: &[u8],
    follow: bool,
    start: Option<&WorkingDir>,
    cred: &super::permissions::Credentials,
    room: &'a mut MaybeUninit<NodeAttrs>,
) -> Option<(usize, &'a NodeAttrs)> {
    if path.len() >= PATH_MAX {
        return None;
    }
    if !path.starts_with(b"/") {
        let cwd;
        let start = match start {
            Some(dir) => dir,
            None => {
                cwd = try_current_working_dir().ok()?;
                &cwd
            }
        };
        if !matches!(start, WorkingDir::Root) {
            return stat_held(path, follow, start, cred, room);
        }
    }
    // Neither `..` nor a link is followed below, so the root directory counts
    // only as the place where an absolute path starts.
    let root = if cred.chrooted && path.starts_with(b"/") { try_current_dirs().ok()?.1 } else { WorkingDir::Root };
    let start = cached_start(&root)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();
    // One mount-table read: the root, its filesystem, the topology and the
    // table's crossings. A table change after it fails the closing topology
    // comparison, so the components are checked against one table.
    let view = mounts::namespace_view(cred.space, false);
    let (root_mount, root_ino) = view.root();
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_STAT_R_VIEW);
    if let Some((mount, parent, name)) = path_prefix::parent(&view, start, path, cred) {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_STAT_R_PREFIX);
        if !search_cached_parent(&view, mount, &parent, name, cred) {
            return None;
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_STAT_R_SEARCH);
        let (_, attrs) = path_cache::cached_step(&parent, name, true, room)?;
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_STAT_R_STEP);
        if follow && attrs.kind == NodeKind::Symlink || covered(&view, mount, attrs) {
            return None;
        }
        let answer = (!view.stale()).then_some((parent.mount, attrs));
        drop(parent);
        drop(view);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_STAT_R_TAIL);
        return answer;
    }
    if start.is_some() {
        return None;
    }
    let fs = view.filesystem(root_mount).ok()?;
    let mut parent = path_cache::cached_anchor(fs.as_ref(), root_ino)?;
    let mut parent_attrs = path_cache::cached_attrs(&parent)?;
    let mut names = path.split(|&byte| byte == b'/').filter(|name| !name.is_empty()).peekable();
    let trailing_slash = path.ends_with(b"/");
    while let Some(name) = names.next() {
        if name.len() > NAME_MAX || matches!(name, b"." | b"..")
            || parent_attrs.kind != NodeKind::Directory || parent_attrs.nlink == 0
            || !cred.may(parent_attrs.attrs, 1)
            || view.virtual_cover((root_mount, parent.ino), name).is_some()
        {
            return None;
        }
        if names.peek().is_none() {
            let (_, attrs) = path_cache::cached_step(&parent, name, true, room)?;
            if covered(&view, root_mount, attrs)
                || (trailing_slash && attrs.kind != NodeKind::Directory)
                || (follow && attrs.kind == NodeKind::Symlink)
            {
                return None;
            }
            return (!view.stale()).then_some((parent.mount, attrs));
        }
        let mut step = MaybeUninit::uninit();
        let (node, attrs) = path_cache::cached_step(&parent, name, false, &mut step)?;
        if covered(&view, root_mount, attrs) {
            return None;
        }
        parent = node?;
        parent_attrs = *attrs;
    }
    None
}

/// Where the cached prefixes of absolute paths start for a caller whose root
/// directory is `root`, or None when it is on a filesystem without them.
fn cached_start(root: &WorkingDir) -> Option<path_prefix::Start<'_>> {
    match root {
        WorkingDir::Root => Some(None),
        WorkingDir::Fs { mount, dir } => Some(Some((mount.0, dir))),
        WorkingDir::Virtual { .. } | WorkingDir::User { .. } => None,
    }
}

/// Whether something is mounted on the inode `attrs` is of. Only a namespace
/// file is ever mounted on one that is not a directory.
fn covered(view: &mounts::NamespaceView, mount: usize, attrs: &NodeAttrs) -> bool {
    (attrs.kind == NodeKind::Directory || view.covers_files()) && view.enter((mount, attrs.ino)).is_some()
}

fn search_cached_parent(
    view: &mounts::NamespaceView,
    mount: usize,
    parent: &VNode,
    name: &[u8],
    cred: &super::permissions::Credentials,
) -> bool {
    view.virtual_cover((mount, parent.ino), name).is_none()
        && path_cache::cached_search_attrs(parent).is_some_and(|attrs| cred.may(attrs, 1))
}

pub(crate) fn resolve_create_from(
    path: &[u8],
    start: Option<WorkingDir>,
    cred: &super::permissions::Credentials,
) -> Result<Resolved<Vec<u8>>, u64> {
    walk_bytes(path, Mode::Create, start, cred)
}
pub(crate) fn resolve_entry_from(
    path: &[u8],
    start: Option<WorkingDir>,
    cred: &super::permissions::Credentials,
) -> Result<Resolved<Vec<u8>>, u64> {
    walk_bytes(path, Mode::Entry, start, cred)
}

pub(crate) fn resolve_rename_from(
    path: &[u8],
    start: Option<WorkingDir>,
    cred: &super::permissions::Credentials,
) -> Result<Resolved<Vec<u8>>, u64> {
    walk_bytes(path, Mode::Rename, start, cred)
}

/// Whether `cred` may follow a symlink with `link` attributes found in a
/// directory with `dir` attributes. In a sticky directory other users may
/// write, a link is followed only when the follower or the directory's owner
/// owns it, root included; otherwise EACCES. A user who plants a link in
/// `/tmp` under a name another user's program will open cannot redirect
/// that program to a file of the attacker's choosing.
fn may_follow(dir: &super::attrs::InodeAttrs, link: &super::attrs::InodeAttrs, cred: &super::permissions::Credentials) -> Result<(), u64> {
    if dir.is_sticky_world_writable() && link.uid != cred.euid && link.uid != dir.uid {
        return Err(crate::syscall::errno::EACCES as u64);
    }
    Ok(())
}

fn walk(path: &str, mode: Mode) -> Result<Resolved, u64> {
    let cred = super::permissions::Credentials::current(false)?;
    walk_with(path, mode, None, &cred)
}

fn walk_with(path: &str, mode: Mode, start: Option<WorkingDir>, cred: &super::permissions::Credentials) -> Result<Resolved, u64> {
    let raw = walk_bytes(path.as_bytes(), mode, start, cred)?;
    // A lookup's caller acts on the inode the walk found; any other caller,
    // and the creator of an absent name, acts on the final entry by name.
    let by_name = raw.final_part == FinalPart::Name
        && (!matches!(mode, Mode::Lookup { .. }) || matches!(raw.target, Target::Absent { .. }));
    Ok(Resolved { path: text_path(raw.path, by_name)?, target: raw.target, final_part: raw.final_part,
        trailing_slash: raw.trailing_slash, virtual_absent: raw.virtual_absent,
        terminal_attrs: raw.terminal_attrs, pin: raw.pin, entry_dir: raw.entry_dir, held:raw.held,
        entered: raw.entered, virtual_mount: raw.virtual_mount, namespace_root: raw.namespace_root,
        parent: raw.parent, on: raw.on })
}
/// Byte-preserving path resolution for AF_UNIX, including non-UTF-8 components.
/// Creation holds the parent, lookup holds the target, exactly as the text API.
pub(crate) fn resolve_socket_path(path: &[u8], create: bool, cred: &super::permissions::Credentials) -> Result<Resolved<Vec<u8>>, u64> {
    walk_bytes(path, if create { Mode::Create } else { Mode::Lookup { follow: true, probe: false } }, None, cred)
}
fn walk_bytes(path: &[u8], mode: Mode, start: Option<WorkingDir>, cred: &super::permissions::Credentials) -> Result<Resolved<Vec<u8>>, u64> {
    walk_with_unlink(path, mode, start, cred, None)
        .map(|resolved| resolved.expect("ordinary walks always resolve a pathname"))
}

type TerminalUnlink<'a> =
    dyn Fn(&VNode, &[u8]) -> Option<Result<(), crate::fs::errno::Errno>> + 'a;

/// Whether the walk may edit through `mount`. A read-only one refuses in the
/// system call, which puts the other errors first (mount(2), MS_RDONLY).
fn may_unlink(mount: Mount) -> bool {
    mounts::may_write(mount.0).is_ok()
}

/// For plain unlink, let native storage authorize and edit the terminal
/// entry in one lookup. Existing directory, mount and virtual handling
/// remains the fallback when the backend cannot complete the unlink.
pub(crate) fn unlink_from(
    path: &[u8],
    start: Option<WorkingDir>,
    cred: &super::permissions::Credentials,
    unlink: &TerminalUnlink<'_>,
) -> Result<Option<Resolved<Vec<u8>>>, u64> {
    walk_with_unlink(path, Mode::Entry, start, cred, Some(unlink))
}

/// A walk whose view went stale starts again on a new view at most this many
/// times, then finishes on the live table (`NamespaceView::live`).
const MAX_VIEW_RESTARTS: u32 = 16;

/// The full walk. Its mount-table questions are answered from one view of
/// the table (`mount::namespace_view`), and the questions the view does not
/// hold from the live table. Before the unlink callback may edit, and before
/// any answer is returned, the walk checks that the table has not changed
/// since its view; if it has, the walk starts again on a new view. So each
/// answer, live reads included, is the one the table still gives when the
/// walk ends, and the mount it selects is the one the syscall acts on.
///
/// Under mount churn that outlasts the restarts, the walk finishes on the
/// live view: each question reads the table when it is asked, as main's
/// walk did, so the answer and the errors are those main's walk gives
/// (DEV-234(2)).
fn walk_with_unlink(
    path: &[u8],
    mode: Mode,
    start: Option<WorkingDir>,
    cred: &super::permissions::Credentials,
    unlink: Option<&TerminalUnlink<'_>>,
) -> Result<Option<Resolved<Vec<u8>>>, u64> {
    if path.is_empty() {
        return Err(ENOENT as u64);
    }
    if path.len() >= PATH_MAX {
        return Err(ENAMETOOLONG as u64);
    }
    for _ in 0..=MAX_VIEW_RESTARTS {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::Lap::start();
        let view = mounts::namespace_view(cred.space, true);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        if unlink.is_some() { lap.lap(crate::profile::WORK_UW_VIEW); }
        let mut standing = Standing::default();
        let mut result = walk_in(&view, &mut standing, path, mode, start.as_ref(), cred, unlink);
        // An unlink callback that answered checked the view just before it. Each use was
        // counted before this reads: an unmount came before it, or finds it.
        if standing.edited || !view.stale() {
            standing.give(&mut result);
            return result;
        }
    }
    let view = mounts::NamespaceView::live(cred.space);
    let mut before = None;
    loop {
        let mut standing = Standing::default();
        let mut result = walk_in(&view, &mut standing, path, mode, start.as_ref(), cred, unlink);
        let Some(gone) = standing.gone.filter(|_| result.is_err()) else {
            standing.give(&mut result);
            return result;
        };
        // An unmount came between. What is there now is there for the next walk.
        if !mounts::wait_ended(gone)? && before.replace(gone) == Some(gone) {
            return Err(ENOENT as u64);
        }
    }
}

/// Whether `path` starts at the root directory, and not at a directory that the caller
/// gave: with RESOLVE_IN_ROOT that one stands for the root.
pub(crate) fn from_root(path: &[u8], cred: &super::permissions::Credentials) -> bool {
    path.starts_with(b"/") && cred.resolve & resolve::IN_ROOT == 0
}

/// Whether a walk may follow a symbolic link, whose target is `absolute` or not.
fn may_take_link(resolve: u32, absolute: bool) -> Result<(), u64> {
    if resolve & resolve::NO_SYMLINKS != 0 {
        Err(ELOOP as u64)
    } else if absolute && resolve & (resolve::BENEATH | resolve::NO_XDEV) != 0 {
        Err(EXDEV as u64)
    } else {
        Ok(())
    }
}

/// `may_take_link` for a link of /proc that leads to an open file or a directory itself.
fn may_take_magic_link(resolve: u32) -> Result<(), u64> {
    if resolve & (resolve::NO_SYMLINKS | resolve::NO_MAGICLINKS) != 0 {
        Err(ELOOP as u64)
    } else if resolve != 0 {
        Err(EXDEV as u64)
    } else {
        Ok(())
    }
}

/// The mount that the walk stands in.
fn mount_of(stack: &[Frame<'_>], here: &mounts::Here<'_>) -> Option<usize> {
    let id = |node: &Node| match *node {
        Node::Fs(mount, _) => Some(mount.0),
        Node::User(mount, _) => Some(mount as usize),
        Node::Virtual(mount) => mount.map(|(id, _)| id),
        Node::Object(id) => Some(id),
    };
    stack.iter().rev().find_map(|frame| id(&frame.node)).or_else(|| id(&namespace_root(here)))
}

/// One walk on one view, with the use of the mount that it stands on.
fn walk_in(
    view: &mounts::NamespaceView,
    standing: &mut Standing,
    path: &[u8],
    mode: Mode,
    start: Option<&WorkingDir>,
    cred: &super::permissions::Credentials,
    unlink: Option<&TerminalUnlink<'_>>,
) -> Result<Option<Resolved<Vec<u8>>>, u64> {
    let absolute = from_root(path, cred);
    if absolute && cred.resolve & resolve::BENEATH != 0 {
        return Err(EXDEV as u64);
    }
    // An absolute directory open's full walk, timed by piece.
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let profiled = absolute && matches!(mode, Mode::OpenDirectory { .. });
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut piece = |slot: usize| if profiled { lap.lap(slot) };
    // An entry walk (unlink, rmdir), timed by piece.
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut entry_lap = crate::profile::Lap::start();
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut entry_piece = |unlinking: usize, plain: usize| if mode == Mode::Entry {
        entry_lap.lap(if unlink.is_some() { unlinking } else { plain })
    };
    // Both read once, together: what another thread that shares them does
    // meanwhile comes after this walk.
    let (cwd, root) = if cred.chrooted || !absolute && start.is_none() {
        try_current_dirs()?
    } else {
        (WorkingDir::Root, WorkingDir::Root)
    };
    if absolute && unlink.is_none() && cred.resolve == 0
        && matches!(mode, Mode::Lookup { .. } | Mode::OpenDirectory { .. } | Mode::Attributes { .. })
    {
        if let Some(resolved) = walk_cached_prefix(view, standing, &root, path, mode, cred) {
            return resolved.map(Some);
        }
    }
    if absolute && mode == Mode::Entry {
        if let Some(edit) = unlink.and_then(|unlink| unlink_cached_prefix(view, standing, &root, path, cred, unlink)) {
            standing.edited = true;
            return edit.map(|()| None);
        }
    }
    if let (Some(unlink), Some(WorkingDir::Fs { mount, dir })) = (unlink, start) {
        if mode == Mode::Entry {
            if let Some(edit) = unlink_held_name(view, standing, (*mount, dir), path, cred, unlink) {
                standing.edited = true;
                return edit.map(|()| None);
            }
        }
    }
    let start = start.unwrap_or(&cwd);
    // The directory `/` names, which `..` does not leave.
    let open_cache = mode.open_cache();
    let own = view.space();
    // A caller that has changed its root is not led into another namespace,
    // whose directories cannot be below that root.
    let chrooted = !matches!(root, WorkingDir::Root);
    let (mut root, mut root_space) = frames_with_cache(&root, open_cache, own)?;
    // `space` is the mount namespace of the directories in `stack`.
    let (mut stack, mut space) = if absolute {
        (copy_frames(&root)?, root_space)
    } else {
        frames_with_cache(start, open_cache, own)?
    };
    let confined = cred.resolve & (resolve::BENEATH | resolve::IN_ROOT) != 0;
    let since = if confined { places() } else { None };
    if confined {
        (root, root_space) = (copy_frames(&stack)?, space);
    }
    let mut stepped_up = false;
    // With RESOLVE_NO_XDEV, the mount to stay in.
    let stays = |stack: &[Frame<'_>], space: usize| {
        (cred.resolve & resolve::NO_XDEV != 0).then(|| mount_of(stack, &mounts::Here::new(view, Some(space))))
    };
    let first_mount = stays(&stack, space);
    let mut trailing_slash = path.ends_with(b"/");
    let follow_final = match mode {
        Mode::Lookup { follow, .. } | Mode::OpenDirectory { follow } | Mode::Attributes { follow } => follow || trailing_slash,
        Mode::Entry | Mode::Rename | Mode::Create => false,
    };
    let mut pending = Vec::new();
    push_components(&mut pending, path)?;
    // Each component replaces it, so a pathname without one keeps this.
    let mut final_part = FinalPart::RootDir;
    let mut links = 0u32;
    // Whether the top of the stack is a directory: every component is looked
    // up in, or steps out of, one.
    let mut top_is_dir = true;
    // The final component names nothing below `/dev` or `/proc`.
    let mut virtual_absent = false;
    let mut terminal_attrs = None;
    let mut terminal_parent = None;
    let mut component_attrs = None;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    piece(crate::profile::WORK_ODW_START);
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    entry_piece(crate::profile::WORK_UW_FRAMES, crate::profile::WORK_EW_FRAMES);

    while let Some(name) = pending.pop() {
        if stays(&stack, space) != first_mount {
            return Err(EXDEV as u64);
        }
        let is_final = pending.is_empty();
        let previous_attrs = component_attrs.take();
        let mut parent_cache = open_cache;
        let mut lookup_cache = open_cache;
        if unlink.is_some() && !trailing_slash {
            let named = |name: &[u8]| !matches!(name, b"." | b"..");
            if is_final && named(&name) {
                parent_cache = path_cache::OpenCache::FillNames;
            }
            if let [last] = pending.as_slice() {
                if named(last) {
                    lookup_cache = path_cache::OpenCache::FillNames;
                }
            }
        }
        if is_final && !trailing_slash && matches!(mode, Mode::Lookup { probe: true, .. }) {
            lookup_cache = path_cache::OpenCache::Probe;
        }
        if !top_is_dir {
            return Err(ENOTDIR as u64);
        }
        // Root bypasses the search-permission check. Entering a virtual mount from
        // the namespace root needs no filesystem inode lookup in that case: taking
        // the whole root filesystem lock here makes even /proc/net/pnp wait
        // behind unrelated file writes. Other callers still check the real
        // directory's search permissions below.
        let here = mounts::Here::new(view, Some(space));
        let current = top(&stack, &here);
        standing.step(view, current)?;
        let virtual_cover = match current {
            Node::Fs(mount, dir) => crossing(view, || here.virtual_cover((mount.0, dir), &name))?,
            _ => None,
        };
        let entering_virtual_mount = virtual_cover.is_some();
        let searched_inode = if entering_virtual_mount && cred.searches_all() {
            None
        } else if let Node::Fs(mount, dir) = current {
            let (node, inode) = walk_node(view, stack.last(), mount, dir, previous_attrs, parent_cache)?;
            // A removed directory has no entry but these two.
            let inode = if matches!(&*name, b"." | b"..") { any_directory(inode)? } else { live_directory(inode)? };
            if !crate::fs::vfs::acl::may(cred, node.filesystem.as_ref(), node.ino, inode.attrs, 1) {
                return Err(crate::syscall::errno::EACCES as u64);
            }
            Some((node, inode))
        } else if let Node::User(mount, node) = current {
            let attr = super::ufs::path::getattr(mount, node)?;
            let attrs = super::ufs::path::attrs(attr);
            if !attrs.is_dir() { return Err(ENOTDIR as u64); }
            if !cred.may(attrs, 1) { return Err(crate::syscall::errno::EACCES as u64); }
            None
        } else {
            None
        };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        piece(crate::profile::WORK_ODW_SEARCH);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        entry_piece(crate::profile::WORK_UW_SEARCH, crate::profile::WORK_EW_SEARCH);
        match name.as_ref() {
            b"." => {
                final_part = FinalPart::SelfDir;
                // The search check already verified this directory.
                continue;
            }
            b".." => {
                final_part = FinalPart::ParentDir;
                stepped_up = true;
                if is_root(&stack, &root) {
                    if cred.resolve & resolve::BENEATH != 0 {
                        return Err(EXDEV as u64);
                    }
                } else {
                    let parent = match current {
                        // The root of a detached mount has no directory above it.
                        Node::User(mount, ufs_abi::payload::ROOT) if !stack.is_empty() => Some(view.covered_parent(mount as usize).map(|(id, ino)| (Mount(id), ino)).ok_or(ENOENT as u64)?),
                        _ => None,
                    };
                    stack.pop();
                    if let Some((mount, ino)) = parent {
                        if top(&stack, &here) != Node::Fs(mount, ino) { return Err(ENOENT as u64); }
                    }
                }
                continue;
            }
            _ => final_part = FinalPart::Name,
        }
        match current {
            Node::User(mount, dir) => {
                match super::ufs::path::lookup(mount, dir, &name) {
                    Ok(attr) => {
                        top_is_dir = super::ufs::path::attrs(attr).is_dir();
                        stack.try_reserve(1).map_err(|_| 12u64)?;
                        stack.push(Frame { name, node: Node::User(mount, attr.node), pin: None });
                    }
                    Err(errno) if errno == ENOENT as u64 && is_final => {
                        if confined {
                            stay_below(&root, &stack, stepped_up, since)?;
                        }
                        let mut path = join(&stack)?;
                        path.try_reserve(name.len() + 1).map_err(|_| 12u64)?;
                        if !stack.is_empty() { path.push(b'/'); }
                        path.extend_from_slice(&name);
                        if path.len() >= PATH_MAX { return Err(ENAMETOOLONG as u64); }
                        return Ok(Some(Resolved { path, target: Target::User { mount, node: 0, parent: Some(dir) },
                            final_part, trailing_slash, virtual_absent: false, terminal_attrs: None,
                            pin: None, entry_dir: None, held:None, entered: None, virtual_mount: None, namespace_root: view.root(), parent: 0, on: None }));
                    }
                    Err(errno) => return Err(errno),
                }
            }
            Node::Object(_) => return Err(ENOTDIR as u64),
            Node::Virtual(_) => {
                // devfs and procfs take locks no filesystem guard is held
                // across.
                let name = own_name(&stack, name)?;
                stack.try_reserve(1).map_err(|_| 12u64)?;
                stack.push(Frame {
                    name,
                    node: Node::Virtual(None),
                    pin: None,
                });
                let joined = virtual_text(&stack)?;
                let link = match core::str::from_utf8(&joined) {
                    Ok(path) if !is_final || follow_final => {
                        // The root or working directory of a process is
                        // entered itself: it may have no name here.
                        if let Some(dir) = crate::fs::procfs::follow_dir(path) {
                            let (dir, theirs) = dir?;
                            may_take_magic_link(cred.resolve)?;
                            links += 1;
                            if links > MAX_SYMLINKS {
                                return Err(ELOOP as u64);
                            }
                            (stack, space) = frames_with_cache(&dir, open_cache, theirs)?;
                            // As a descriptor's link, below.
                            if chrooted && space != root_space { return Err(ENOENT as u64); }
                            relative_path(&stack, &root)?;
                            top_is_dir = true;
                            final_part = FinalPart::SelfDir;
                            continue;
                        }
                        // A magic link carries its checked snapshot across the
                        // walk/open boundary. The display bytes are for readlink only.
                        if let Some(fd) = crate::fs::procfs::follow_fd(path) {
                            let held = fd?;
                            may_take_magic_link(cred.resolve)?;
                            links += 1;
                            if links > MAX_SYMLINKS {
                                return Err(ELOOP as u64);
                            }
                            if !is_final || trailing_slash {
                                let (mount, dir) = crate::fs::procfs::held_node(&held)
                                    .ok_or(ENOTDIR as u64)?;
                                let start = WorkingDir::Fs { mount: Mount(mount), dir };
                                (stack, space) = frames_with_cache(&start, open_cache, own)?;
                                // Reject jumps outside the caller's root before processing '..'.
                                if chrooted && space != root_space { return Err(ENOENT as u64); }
                                relative_path(&stack, &root)?;
                                top_is_dir = true;
                                final_part = FinalPart::SelfDir;
                                continue;
                            }
                            // Stat, access, chdir and exec use this inode. Open also
                            // needs the descriptor's mount restrictions and open name.
                            let mut target = Target::Virtual;
                            let mut pin = None;
                            if let Some((mount, node)) = crate::fs::procfs::held_node(&held) {
                                let attrs = node.filesystem.getattr(node.ino)?;
                                target = Target::Inode {
                                    mount: Mount(mount), ino: node.ino, file_type: attrs.kind,
                                };
                                terminal_attrs = Some((node.mount, attrs));
                                pin = Some(node);
                            }
                            return Ok(Some(Resolved {
                                path: joined,
                                target,
                                final_part,
                                trailing_slash,
                                virtual_absent: false,
                                terminal_attrs,
                                pin,
                                entry_dir: None,
                                held: Some(held),
                                entered: None,
                                virtual_mount: None,
                                namespace_root: view.root(),
                                parent: 0,
                                on: None,
                            }));
                        }
                        crate::fs::devfs::links::target(path)
                            .or_else(|| crate::fs::procfs::link_target(path, virtual_mount(&stack)))
                    }
                    _ => None,
                };
                if let Some(target) = link {
                    let target = target?;
                    may_take_link(cred.resolve, target.starts_with(b"/"))?;
                    links += 1;
                    if links > MAX_SYMLINKS {
                        return Err(ELOOP as u64);
                    }
                    // The link's own frame: a relative target is resolved
                    // in the directory that holds the link.
                    stack.pop();
                    if target.starts_with(b"/") {
                        stack = copy_frames(&root)?;
                        space = root_space;
                    }
                    push_link_components(&mut pending, &target)?;
                    if pending.iter().map(|name| name.len() + 1).sum::<usize>() >= PATH_MAX {
                        return Err(ENAMETOOLONG as u64);
                    }
                    continue;
                }
                match core::str::from_utf8(&joined).ok().and_then(virtual_entry) {
                    Some(is_dir) => top_is_dir = is_dir,
                    None if is_final => {
                        virtual_absent = true;
                        top_is_dir = false;
                    }
                    None => return Err(ENOENT as u64),
                }
            }
            Node::Fs(mount, dir) => {
                if let Some(entered) = virtual_cover {
                    stack.try_reserve(1).map_err(|_| 12u64)?;
                    stack.push(Frame { name, node: entered_node(entered), pin: None });
                    continue;
                }
                let (parent_node, dir_inode) = searched_inode.ok_or(ENOTDIR as u64)?;
                // The edit does not look for a mount on the file: the caller
                // removes a name the walk has looked up instead.
                if let Some(unlink) = unlink.filter(|_| is_final && !trailing_slash && !here.covers_files()) {
                    // The edit can skip allocating the physical pathname,
                    // but must respect its limit after symlink expansion.
                    let length = stack.iter().fold(name.len() + 1, |size, frame| {
                        size.saturating_add(frame.name.len() + 1)
                    });
                    if length >= PATH_MAX {
                        return Err(ENAMETOOLONG as u64);
                    }
                    // Edit only on the table as it still is: a stale view
                    // returns here and walk_with_unlink starts again, on a
                    // new view or on the live one, whose `stale` is false.
                    if view.stale() {
                        return Err(crate::syscall::errno::EAGAIN as u64);
                    }
                    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                    entry_piece(crate::profile::WORK_UW_LENGTH, crate::profile::WORK_UW_LENGTH);
                    let answered = may_unlink(mount).then(|| unlink(&parent_node, &name)).flatten();
                    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                    entry_piece(crate::profile::WORK_UW_BACKEND, crate::profile::WORK_UW_BACKEND);
                    if let Some(result) = answered {
                        standing.edited = true;
                        drop(parent_node);
                        drop(stack);
                        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                        entry_piece(crate::profile::WORK_UW_RELEASE, crate::profile::WORK_UW_RELEASE);
                        result?;
                        return Ok(None);
                    }
                }
                let fs = &parent_node.filesystem;
                let terminal = is_final && mode.uses_terminal_attrs();
                let found = if terminal {
                    mounts::heard(parent_node.mount, &**fs, path_cache::lookup_terminal(&parent_node, &name, follow_final))?
                } else {
                    let opened = match lookup_cache {
                        path_cache::OpenCache::Fill => path_cache::lookup_open(&parent_node, &name),
                        policy => {
                            path_cache::lookup_open_with(&parent_node, &name, policy)
                        }
                    };
                    mounts::heard(parent_node.mount, &**fs, opened)?.map(|(node, attrs)| (Some(node), attrs))
                };
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                piece(crate::profile::WORK_ODW_LOOKUP);
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                entry_piece(crate::profile::WORK_EW_LOOKUP, crate::profile::WORK_EW_LOOKUP);
                let Some((node, inode)) = found else {
                    if !is_final {
                        return Err(ENOENT as u64);
                    }
                    if confined {
                        stay_below(&root, &stack, stepped_up, since)?;
                    }
                    let (pin, entry_dir) = match mode {
                        Mode::Lookup { .. } | Mode::OpenDirectory { .. } | Mode::Attributes { .. } => (Some(parent_node.clone()), None),
                        Mode::Rename => (None, Some(parent_node.clone())),
                        Mode::Create => (None, Some(parent_node.clone())),
                        Mode::Entry => (None, Some(parent_node.clone())),
                    };
                    let mut absent = join(&stack)?;
                    absent.try_reserve(name.len() + 1).map_err(|_| 12u64)?;
                    if !stack.is_empty() {
                        absent.push(b'/');
                    }
                    absent.extend_from_slice(&name);
                    return Ok(Some(Resolved {
                        path: absent,
                        target: Target::Absent { mount, parent: dir },
                        final_part,
                        trailing_slash,
                        virtual_absent,
                        terminal_attrs: None,
                        pin,
                        entry_dir,
                        held: None,
                        entered: None,
                        virtual_mount: None,
                        namespace_root: view.root(),
                        parent: dir,
                        on: None,
                    }));
                };
                let ino = inode.ino;
                if inode.kind == NodeKind::Directory || here.covers_files() {
                    if let Some(entered) = crossing(view, || here.enter((mount.0, ino)))? {
                        top_is_dir = !matches!(entered, mounts::Entered::Object(_));
                        stack.try_reserve(1).map_err(|_| 12u64)?;
                        stack.push(Frame { name, node: entered_node(entered), pin: None });
                        continue;
                    }
                }
                if inode.kind == NodeKind::Symlink && (!is_final || follow_final) {
                    may_follow(&dir_inode.attrs, &inode.attrs, cred)?;
                    links += 1;
                    if links > MAX_SYMLINKS {
                        return Err(ELOOP as u64);
                    }
                    let target = fs.readlink(ino)?;
                    if target.is_empty() {
                        return Err(ENOENT as u64);
                    }
                    may_take_link(cred.resolve, target.starts_with(b"/"))?;
                    // A final link to `dir/` names a directory, as the
                    // pathname `dir/` would.
                    if is_final && target.ends_with(b"/") {
                        trailing_slash = true;
                    }
                    if target.starts_with(b"/") {
                        stack = copy_frames(&root)?;
                        space = root_space;
                    }
                    push_link_components(&mut pending, &target)?;
                    // What is left to resolve is held to the pathname limit.
                    if pending.iter().map(|name| name.len() + 1).sum::<usize>() >= PATH_MAX {
                        return Err(ENAMETOOLONG as u64);
                    }
                    if pending.is_empty() {
                        // The link names `/` itself.
                        final_part = FinalPart::RootDir;
                    }
                    continue;
                }
                top_is_dir = inode.kind == NodeKind::Directory;
                component_attrs = Some(inode);
                if terminal {
                    let device = node.as_ref().map_or(parent_node.mount, |node| node.mount);
                    terminal_attrs = Some((device, inode));
                    if mode == Mode::Entry {
                        terminal_parent = Some(parent_node);
                    }
                }
                stack.try_reserve(1).map_err(|_| 12u64)?;
                stack.push(Frame {
                    name,
                    node: Node::Fs(mount, ino),
                    pin: node,
                });
            }
        }
    }

    if trailing_slash && !top_is_dir && !virtual_absent {
        return Err(ENOTDIR as u64);
    }
    if stays(&stack, space) != first_mount {
        return Err(EXDEV as u64);
    }
    if confined {
        let directories = stack.len() - usize::from(!top_is_dir);
        stay_below(&root, &stack[..directories], stepped_up, since)?;
    }
    let here = mounts::Here::new(view, Some(space));
    let (mut held, mut entered, mut through, mut parent) = (None, None, None, 0);
    let last = top(&stack, &here);
    standing.step(view, last)?;
    let (target, pin, entry_dir) = match last {
        Node::Fs(mount, ino) => {
            let (inode, pin) = match terminal_attrs {
                Some((_, attrs)) => (attrs, None),
                None => {
                    let (node, inode) = walk_node(view, stack.last(), mount, ino, component_attrs, open_cache)?;
                    if mode.uses_terminal_attrs() || matches!(mode, Mode::OpenDirectory { .. }) {
                        terminal_attrs = Some((node.mount, inode));
                    }
                    let pin = matches!(mode, Mode::Lookup { .. } | Mode::OpenDirectory { .. }).then_some(node);
                    (inode, pin)
                }
            };
            // The final name's directory is the frame below it, on the same
            // filesystem unless the name is a filesystem root.
            let below = stack.len().checked_sub(2).map_or_else(|| namespace_root(&here), |i| stack[i].node);
            if let Node::Fs(dir_mount, dir) = below {
                parent = if dir_mount == mount && !stack.is_empty() { dir } else { 0 };
            }
            let entry_dir = match (mode, final_part, below) {
                (Mode::Rename | Mode::Entry, FinalPart::Name, Node::Fs(dir_mount, dir))
                    if dir_mount == mount =>
                {
                    Some(match terminal_parent.or_else(|| stack.len().checked_sub(2).and_then(|i| stack[i].pin.clone())) {
                        Some(parent) => parent,
                        None => view.filesystem(mount.0)?.open(dir)?,
                    })
                }
                _ => None,
            };
            let target = Target::Inode {
                mount,
                ino,
                file_type: inode.kind,
            };
            (target, pin, entry_dir)
        }
        Node::User(mount, node) => {
            let below = |at: usize| at.checked_sub(1).map_or_else(|| namespace_root(&here), |at| stack[at].node);
            let parent = stack.len().checked_sub(1).and_then(|at| match below(at) {
                Node::User(parent_mount, parent) if parent_mount == mount => Some(parent),
                _ => None,
            });
            (Target::User { mount, node, parent }, None, None)
        }
        Node::Virtual(mount) => {
            entered = mount.map(|(id, _)| id);
            through = virtual_mount(&stack);
            (Target::Virtual, None, None)
        }
        Node::Object(id) => {
            entered = Some(id);
            if !matches!(mode, Mode::Entry | Mode::Rename | Mode::Create) {
                let object = mounts::object(id).ok_or(ENOENT as u64)?;
                held = Some(crate::fs::procfs::mounted_object(object.as_ref())?);
            }
            (Target::Virtual, None, None)
        }
    };
    let path = virtual_text(&stack)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    piece(crate::profile::WORK_ODW_TAIL);
    Ok(Some(Resolved {
        path,
        target,
        final_part,
        trailing_slash,
        virtual_absent,
        terminal_attrs,
        pin,
        entry_dir,
        held,
        entered,
        virtual_mount: through,
        namespace_root: view.root(),
        parent,
        on: None,
    }))
}

/// Plain unlink's terminal edit from a cached directory prefix, as
/// `walk_cached_prefix` answers a lookup: the parent comes from the pathname
/// cache with each directory's search permission rechecked, and the edit
/// runs only on the view the parent came from. A prefix the cache does not
/// hold, or an edit the backend declines, returns to the full walk.
fn unlink_cached_prefix(
    view: &mounts::NamespaceView,
    standing: &mut Standing,
    root: &WorkingDir,
    path: &[u8],
    cred: &super::permissions::Credentials,
    unlink: &TerminalUnlink<'_>,
) -> Option<Result<(), u64>> {
    let (mount, parent, name) = path_prefix::parent(view, cached_start(root)?, path, cred)?;
    standing.step(view, Node::Fs(Mount(mount), parent.ino)).ok()?;
    if !search_cached_parent(view, mount, &parent, name, cred) || view.covers_files() || view.stale()
        || !may_unlink(Mount(mount))
    {
        return None;
    }
    unlink(&parent, name).map(|result| result.map_err(Into::into))
}

/// Plain unlink of one name in a held directory, `unlinkat(dirfd, name, 0)`.
/// The full walk starts by rebuilding the directory's ancestry (`ancestry`),
/// which names each ancestor by opening its parent and reading the parent's
/// entries, to make frames that one name neither pops nor joins. The edit
/// needs only the directory, its search permission and the name's cover, so
/// it takes them from the held directory itself. POSIX bounds ENAMETOOLONG
/// by the pathname given, here one name within NAME_MAX, so the directory's
/// own depth adds no limit. A name a virtual filesystem may cover, a name
/// that is not one ordinary component, or an edit the backend declines
/// returns to the full walk.
fn unlink_held_name(
    view: &mounts::NamespaceView,
    standing: &mut Standing,
    (mount, dir): (Mount, &Arc<VNode>),
    name: &[u8],
    cred: &super::permissions::Credentials,
    unlink: &TerminalUnlink<'_>,
) -> Option<Result<(), u64>> {
    if name.is_empty() || name.len() > NAME_MAX || name.contains(&b'/') || matches!(name, b"." | b"..")
        || view.virtual_parent(dir.ino) || view.covers_files()
    {
        return None;
    }
    standing.step(view, Node::Fs(mount, dir.ino)).ok()?;
    let searched = path_cache::OpenCache::FillNames
        .attrs(dir.filesystem.as_ref(), dir.ino)
        .map_err(u64::from)
        .and_then(live_directory)
        .and_then(|attrs| {
            if crate::fs::vfs::acl::may(cred, dir.filesystem.as_ref(), dir.ino, attrs.attrs, 1) {
                Ok(())
            } else {
                Err(crate::syscall::errno::EACCES as u64)
            }
        });
    if let Err(error) = searched {
        return Some(Err(error));
    }
    // Edit only on the table as it still is, as the full walk does.
    if view.stale() || !may_unlink(mount) {
        return None;
    }
    unlink(dir, name).map(|result| result.map_err(Into::into))
}

fn walk_cached_prefix(
    view: &mounts::NamespaceView,
    standing: &mut Standing,
    root: &WorkingDir,
    path: &[u8],
    mode: Mode,
    cred: &super::permissions::Credentials,
) -> Option<Result<Resolved<Vec<u8>>, u64>> {
    let (mount, parent, name) = path_prefix::parent(view, cached_start(root)?, path, cred)?;
    if !search_cached_parent(view, mount, &parent, name, cred) {
        return None;
    }
    standing.step(view, Node::Fs(Mount(mount), parent.ino)).ok()?;
    let follow = matches!(
        mode,
        Mode::Lookup { follow: true, .. } | Mode::OpenDirectory { follow: true } | Mode::Attributes { follow: true }
    );
    // A directory open reuses resident bindings and leaves a miss unfilled,
    // as its full walk does (`Mode::open_cache`).
    let policy = match mode {
        Mode::Lookup { probe: true, .. } if !path.ends_with(b"/") => path_cache::OpenCache::Probe,
        _ => mode.open_cache(),
    };
    let found = if mode.uses_terminal_attrs() {
        path_cache::lookup_terminal(&parent, name, follow)
    } else {
        path_cache::lookup_open_with(&parent, name, policy)
            .map(|found| found.map(|(node, attrs)| (Some(node), attrs)))
    };
    let directory = parent.ino;
    let (target, pin, terminal_attrs) = match mounts::heard(parent.mount, &*parent.filesystem, found) {
        Ok(Some((node, attrs))) => {
            if follow && attrs.kind == NodeKind::Symlink || covered(view, mount, &attrs) {
                return None;
            }
            let device = node.as_ref().map_or(parent.mount, |node| node.mount);
            let target = Target::Inode { mount: Mount(mount), ino: attrs.ino, file_type: attrs.kind };
            (target, node.filter(|_| !mode.uses_terminal_attrs()), Some((device, attrs)))
        }
        Ok(None) => (Target::Absent { mount: Mount(mount), parent: parent.ino }, Some(parent), None),
        Err(error) => return Some(Err(error.into())),
    };
    // The pathname is the one from the root of the mount tree.
    let physical = match root {
        WorkingDir::Root => copy_bytes(path),
        _ => {
            let (frames, _) = frames_with_cache(root, mode.open_cache(), view.space()).ok()?;
            let whole = below(join(&frames), path);
            // The full walk knows which pathnames may be longer.
            if whole.as_ref().is_ok_and(|whole| whole.len() >= PATH_MAX) { return None; }
            whole
        }
    };
    Some(physical.map(|path| Resolved {
        path,
        target,
        final_part: FinalPart::Name,
        trailing_slash: false,
        virtual_absent: false,
        terminal_attrs,
        pin,
        entry_dir: None,
        held: None,
        entered: None,
        virtual_mount: None,
        namespace_root: view.root(),
        parent: directory,
        on: None,
    }))
}

/// The absolute pathname `path` below the directory with the pathname `root`.
fn below(root: Result<Vec<u8>, u64>, path: &[u8]) -> Result<Vec<u8>, u64> {
    let mut whole = root?;
    if whole == b"/" {
        whole.clear();
    }
    whole.try_reserve_exact(path.len()).map_err(|_| 12u64)?;
    whole.extend_from_slice(path);
    Ok(whole)
}

/// An existing filesystem inode, and the use of its mount.
pub struct FoundFile {
    pub mount: Mount,
    /// Holds the inode while it is read.
    pub node: Arc<VNode>,
    /// The inode's physical absolute pathname.
    pub path: Vec<u8>,
    _on: Option<MountPin>,
}

/// Resolve `path`, following symlinks, to an existing filesystem inode, as a
/// program loader needs.
pub fn resolve_file(path: &str) -> Result<FoundFile, u64> {
    let Resolved { target, pin, path, on, .. } = resolve_bytes(path.as_bytes(), true)?;
    match target {
        Target::Inode { mount, .. } => Ok(FoundFile { mount, node: pin.ok_or(EIO as u64)?, path, _on: on }),
        Target::Absent { .. } => Err(ENOENT as u64),
        Target::Virtual | Target::User { .. } => Err(crate::syscall::errno::EACCES as u64),
    }
}

pub(crate) fn resolve_bytes(path: &[u8], follow: bool) -> Result<Resolved<Vec<u8>>, u64> {
    let cred = super::permissions::Credentials::current(false)?;
    walk_bytes(path, Mode::Lookup { follow, probe: false }, None, &cred)
}

/// A process's working directory.
#[derive(Clone, Debug)]
pub enum WorkingDir {
    /// `/`, which can be neither renamed nor removed.
    Root,
    /// A filesystem directory, held so that it stays the same directory.
    Fs { mount: Mount, dir: Arc<VNode> },
    /// A directory of a virtual filesystem: the mount it was entered through,
    /// when that is known, and the pathname its entries are looked up by. The
    /// mount is what places it: one whose mount is unknown, or has gone, has
    /// no pathname and no `..`.
    Virtual { mount: Option<usize>, path: String },
    /// A daemon directory kept alive by its open description.
    User { mount: u64, node: u64, handle: Arc<dyn crate::ipc::object::IpcFile> },
}

impl Default for WorkingDir {
    fn default() -> Self {
        WorkingDir::Root
    }
}

impl WorkingDir {
    /// The mount it is on. None for `/`, whose mount stays while the namespace has a
    /// process, and for a virtual filesystem's that is not known.
    fn mount(&self) -> Option<usize> {
        match self {
            Self::Root => None,
            Self::Fs { mount, .. } => Some(mount.0),
            Self::Virtual { mount, .. } => *mount,
            Self::User { mount, .. } => Some(*mount as usize),
        }
    }

    /// `clone`, refusing instead of stopping the kernel when a virtual
    /// directory's name cannot be copied.
    fn try_clone(&self) -> Result<Self, core::alloc::AllocError> {
        Ok(match self {
            Self::Virtual { mount, path } => {
                let mut copy = String::new();
                copy.try_reserve_exact(path.len()).map_err(|_| core::alloc::AllocError)?;
                copy.push_str(path);
                Self::Virtual { mount: *mount, path: copy }
            }
            Self::Root => Self::Root,
            Self::Fs { mount, dir } => Self::Fs { mount: *mount, dir: dir.clone() },
            Self::User { mount, node, handle } => Self::User { mount: *mount, node: *node, handle: handle.clone() },
        })
    }
}

/// A working or root directory, and its mount, which the process uses.
#[derive(Clone, Debug, Default)]
pub struct HeldDir {
    dir: WorkingDir,
    mount: Option<MountPin>,
}

impl HeldDir {
    /// ENOENT if an unmount has taken the directory's mount since the walk that found it.
    pub fn new(dir: WorkingDir) -> Result<Self, u64> {
        let mount = dir.mount().map(mounts::pin).transpose()?;
        Ok(Self { dir, mount })
    }

    fn try_clone(&self) -> Result<Self, core::alloc::AllocError> {
        Ok(Self { dir: self.dir.try_clone()?, mount: self.mount.clone() })
    }
}

/// A process's working directory and its root directory.
#[derive(Debug)]
struct Dirs {
    cwd: HeldDir,
    root: HeldDir,
    /// The file creation mask, which travels with the directories: `CLONE_FS`
    /// threads share it, so a umask in one applies to the others.
    umask: u32,
}

/// The mask a process starts with: no write permission for group or other.
pub const DEFAULT_UMASK: u32 = 0o022;

impl Default for Dirs {
    fn default() -> Self {
        Self { cwd: HeldDir::default(), root: HeldDir::default(), umask: DEFAULT_UMASK }
    }
}

/// The working and root directories and the file creation mask a process
/// holds. Threads created with `CLONE_FS` share them, so a chdir, fchdir,
/// chroot or umask in one of them changes them for the others too; fork, spawn and a
/// clone without `CLONE_FS` start from a copy. Its lock is only taken under
/// the process manager's, and no other lock is taken under it. An exited row
/// holds no share (`release`) and reads as `/` with the default mask.
#[derive(Debug)]
pub struct SharedWorkingDir(Option<Arc<spin::Mutex<Dirs>>>);

impl Default for SharedWorkingDir {
    fn default() -> Self {
        Self(Some(Arc::new(spin::Mutex::new(Dirs::default()))))
    }
}

impl SharedWorkingDir {
    /// The same working directory, for a thread created with `CLONE_FS`.
    pub fn share(&self) -> Self {
        Self(self.0.clone())
    }

    /// Whether `other` is this same working directory, shared by `CLONE_FS`.
    pub fn same_as(&self, other: &Self) -> bool {
        matches!((&self.0, &other.0), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
    }

    /// What stands for this directory and those that share it (kcmp(2)).
    pub(crate) fn identity(&self) -> usize {
        self.0.as_ref().map_or(0, |shared| Arc::as_ptr(shared) as usize)
    }

    /// Separate working and root directories that start where these are.
    pub fn copy(&self) -> Self {
        let dirs = self.0.as_ref().map_or_else(Dirs::default, |shared| {
            let dirs = shared.lock();
            Dirs { cwd: dirs.cwd.clone(), root: dirs.root.clone(), umask: dirs.umask }
        });
        Self(Some(Arc::new(spin::Mutex::new(dirs))))
    }

    /// `copy`, refusing instead of stopping the kernel when the copy cannot be
    /// allocated: fork, spawn and a clone without `CLONE_FS` make it before
    /// they publish the child (E1-13, DEV-68(1)).
    pub fn try_copy(&self) -> Result<Self, core::alloc::AllocError> {
        let dirs = match self.0.as_ref() {
            None => Dirs::default(),
            Some(shared) => {
                let dirs = shared.lock();
                Dirs { cwd: dirs.cwd.try_clone()?, root: dirs.root.try_clone()?, umask: dirs.umask }
            }
        };
        Ok(Self(Some(Arc::try_new(spin::Mutex::new(dirs))?)))
    }

    /// `default`, refusing instead of stopping the kernel when the share
    /// cannot be allocated (E1-13, DEV-68(1)).
    pub fn try_new() -> Result<Self, core::alloc::AllocError> {
        Ok(Self(Some(Arc::try_new(spin::Mutex::new(Dirs::default()))?)))
    }

    /// The file creation mask, and whether the root directory is another than
    /// that of the mount namespace.
    pub fn umask_and_chrooted(&self) -> (u32, bool) {
        self.0.as_ref().map_or((DEFAULT_UMASK, false), |dirs| {
            let dirs = dirs.lock();
            (dirs.umask, !matches!(dirs.root.dir, WorkingDir::Root))
        })
    }

    /// Set the file creation mask the sharing threads use; the previous mask.
    pub fn set_umask(&self, mask: u32) -> u32 {
        match &self.0 {
            Some(shared) => core::mem::replace(&mut shared.lock().umask, mask),
            None => DEFAULT_UMASK,
        }
    }

    pub fn root_dir(&self) -> WorkingDir {
        self.0
            .as_ref()
            .map_or(WorkingDir::Root, |dirs| dirs.lock().root.dir.clone())
    }

    pub fn get(&self) -> WorkingDir {
        self.0.as_ref().map_or(WorkingDir::Root, |dirs| dirs.lock().cwd.dir.clone())
    }

    /// Make `dir` the working directory. The one it replaces is returned so
    /// the caller can release it after the process manager; a row that has
    /// released its working directory gets `dir` back.
    pub fn replace(&self, dir: HeldDir) -> HeldDir {
        match &self.0 {
            Some(shared) => core::mem::replace(&mut shared.lock().cwd, dir),
            None => dir,
        }
    }

    /// Make `dir` the root directory, returning the one it replaces as
    /// `replace` does.
    pub fn replace_root(&self, dir: HeldDir) -> HeldDir {
        match &self.0 {
            Some(shared) => core::mem::replace(&mut shared.lock().root, dir),
            None => dir,
        }
    }

    /// Move the directories to a copy of their mount namespace: `ids` pairs
    /// each mount with its copy. A directory of another namespace stays.
    pub fn remap(&self, ids: &[(usize, MountPin)]) {
        let Some(shared) = &self.0 else { return };
        let mut dirs = shared.lock();
        let Dirs { cwd, root, .. } = &mut *dirs;
        for held in [cwd, root] {
            let Some((_, copy)) = held.dir.mount().and_then(|id| ids.iter().find(|(old, _)| *old == id)) else {
                continue;
            };
            match &mut held.dir {
                WorkingDir::Fs { mount, .. } => mount.0 = copy.id(),
                WorkingDir::User { mount, .. } => *mount = copy.id() as u64,
                WorkingDir::Virtual { mount, .. } => *mount = Some(copy.id()),
                WorkingDir::Root => {}
            }
            held.mount = Some(copy.clone());
        }
    }

    /// Give up this row's share of its working directory, for an exiting
    /// row. The share is returned so the caller can drop it after the
    /// process manager; a `CLONE_FS` thread still running keeps its own.
    pub fn release(&mut self) -> Self {
        Self(self.0.take())
    }
}

fn copy_dir(dir: &WorkingDir) -> Result<WorkingDir, u64> {
    Ok(match dir {
        WorkingDir::Root => WorkingDir::Root,
        WorkingDir::Fs { mount, dir } => WorkingDir::Fs {
            mount: *mount,
            dir: dir.clone(),
        },
        WorkingDir::Virtual { mount, path } => WorkingDir::Virtual { mount: *mount, path: copy_string(path)? },
        WorkingDir::User { mount, node, handle } => WorkingDir::User {
            mount: *mount, node: *node, handle: handle.clone(),
        },
    })
}

/// The calling process's working and root directories; `/` for both when
/// the caller has no process.
fn try_current_dirs() -> Result<(WorkingDir, WorkingDir), u64> {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return Ok((WorkingDir::Root, WorkingDir::Root));
    };
    let guard = crate::process::manager();
    let Some((_, process)) = guard.as_ref().and_then(|m| m.find_process_by_thread(tid)) else {
        return Ok((WorkingDir::Root, WorkingDir::Root));
    };
    let Some(shared) = process.cwd.0.as_ref() else {
        return Ok((WorkingDir::Root, WorkingDir::Root));
    };
    let dirs = shared.lock();
    Ok((copy_dir(&dirs.cwd.dir)?, copy_dir(&dirs.root.dir)?))
}

/// Whether the calling process's root directory is its mount namespace's own.
pub(crate) fn at_namespace_root() -> Result<bool, u64> {
    Ok(matches!(try_current_dirs()?.1, WorkingDir::Root))
}

pub(crate) fn try_current_working_dir() -> Result<WorkingDir, u64> {
    try_current_dirs().map(|(cwd, _)| cwd)
}

/// Make `dir` the calling process's root directory, as chroot does once it
/// holds the directory and has checked the caller may enter it. The threads
/// that share the working directory share the new root.
pub fn set_root(dir: HeldDir) -> Result<(), u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(3u64)?; // ESRCH
    let previous = {
        let guard = crate::process::manager();
        let (_, process) = guard
            .as_ref()
            .and_then(|m| m.find_process_by_thread(tid))
            .ok_or(3u64)?;
        process.cwd.replace_root(dir)
    };
    // Released after the process manager, as chdir releases its old directory.
    drop(previous);
    Ok(())
}

/// The working directory of the calling process; `/` for a caller with none.
pub fn current_working_dir() -> WorkingDir {
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return WorkingDir::Root;
    };
    let manager_guard = crate::process::manager();
    match &*manager_guard {
        Some(manager) => manager
            .find_process_by_thread(thread_id)
            .map(|(_, p)| p.cwd.get())
            .unwrap_or_default(),
        None => WorkingDir::Root,
    }
}

/// The working directory a resolved pathname names, for chdir.
pub fn working_dir<P: AsRef<[u8]>>(resolved: &Resolved<P>) -> Result<WorkingDir, u64> {
    match resolved.target {
        Target::User { node: 0, .. } => Err(ENOENT as u64),
        Target::User { mount, node, parent } => {
            let cred = super::permissions::Credentials::current(false)?;
            let handle = super::ufs::file::UfsFile::working_directory(mount, node, parent, &cred)?;
            Ok(WorkingDir::User { mount, node, handle })
        },
        Target::Absent { .. } => Err(ENOENT as u64),
        Target::Virtual => match core::str::from_utf8(resolved.path.as_ref()).ok().and_then(virtual_entry) {
            Some(true) => Ok(WorkingDir::Virtual {
                mount: resolved.virtual_mount,
                path: copy_string(core::str::from_utf8(resolved.path.as_ref()).map_err(|_| ENOENT as u64)?)?,
            }),
            Some(false) => Err(ENOTDIR as u64),
            None => Err(ENOENT as u64),
        },
        Target::Inode { file_type, .. } if file_type != NodeKind::Directory => Err(ENOTDIR as u64),
        Target::Inode {
            mount, ino, ..
        } if (mount.0, ino) == resolved.namespace_root => Ok(WorkingDir::Root),
        Target::Inode { mount, .. } => {
            let dir = resolved.pin.clone().ok_or(ENOENT as u64)?;
            let dir = dir.filesystem.hold_directory(dir.clone())?;
            Ok(WorkingDir::Fs { mount, dir })
        }
    }
}

/// EACCES unless `cred` may search `dir`, as entering it as the working
/// directory requires. A removed directory is checked by its inode.
pub(crate) fn may_search(
    held: &HeldDir,
    cred: &super::permissions::Credentials,
) -> Result<(), u64> {
    let (mount, handle) = match &held.dir {
        WorkingDir::Virtual { .. } => return Ok(()),
        WorkingDir::User { mount, node, .. } => {
            let attr = super::ufs::path::getattr(*mount, *node)?;
            if !super::ufs::path::attrs(attr).is_dir() { return Err(ENOTDIR as u64); }
            return if cred.may(super::ufs::path::attrs(attr), 1) { Ok(()) }
                else { Err(crate::syscall::errno::EACCES as u64) };
        },
        WorkingDir::Root => (Mount::root(cred.space), None),
        WorkingDir::Fs { mount, dir } => (*mount, Some(dir)),
    };
    let node = match handle {
        Some(node) => node.clone(),
        None => mounts::filesystem(mount.0)?.open(mount.root_inode())?,
    };
    let inode = any_directory(node.filesystem.getattr(node.ino)?)?;
    if !crate::fs::vfs::acl::may(cred, node.filesystem.as_ref(), node.ino, inode.attrs, 1) {
        return Err(crate::syscall::errno::EACCES as u64);
    }
    Ok(())
}

/// The physical pathname of a working directory, derived from the directory
/// itself, as the calling process names it from its root directory. A
/// directory outside that root, or one that no longer has a name, fails with
/// ENOENT instead of returning a relative pathname to POSIX callers.
pub fn working_dir_path(dir: &WorkingDir) -> Result<String, u64> {
    String::from_utf8(working_dir_path_bytes(dir)?).map_err(|_| EIO as u64)
}

pub(crate) fn working_dir_path_bytes(dir: &WorkingDir) -> Result<Vec<u8>, u64> {
    let cred = super::permissions::Credentials::current(false)?;
    let root = if cred.chrooted { try_current_dirs()?.1 } else { WorkingDir::Root };
    let own = cred.space;
    let (root, root_space) = frames(&root, own)?;
    let (mut stack, space) = frames(dir, own)?;
    show_names(&mut stack)?;
    if space != root_space {
        return Err(ENOENT as u64);
    }
    relative_path(&stack, &root)
}

/// The pathname proc_pid_fd(5) and proc_pid_cwd(5) show for a held directory,
/// with " (deleted)" after that of a removed one.
pub(crate) fn shown_dir(dir: &WorkingDir) -> Result<Vec<u8>, u64> {
    if let WorkingDir::Fs { dir: node, .. } = dir {
        if any_directory(node.filesystem.getattr(node.ino)?)?.nlink == 0 {
            let (stack, _) = frames_with_cache(dir, path_cache::OpenCache::Fill, mounts::INITIAL)?;
            if stack.iter().any(|frame| matches!(frame.node, Node::Fs(_, GONE))) { return Err(ENOENT as u64); }
            let (mut path, _) = shown_path(join(&stack)?);
            path.try_reserve_exact(10).map_err(|_| 12u64)?;
            path.extend_from_slice(b" (deleted)");
            return Ok(path);
        }
    }
    Ok(shown_path(physical_path(dir)?).0)
}

/// The physical pathname, from the root of the mount tree.
pub(crate) fn physical_path(dir: &WorkingDir) -> Result<Vec<u8>, u64> {
    let mut stack = frames(dir, mounts::INITIAL)?.0;
    show_names(&mut stack)?;
    join(&stack)
}

/// Where `dir`, the root directory of a process in mount namespace `space`,
/// is: the namespace that holds it, and its pathname there.
pub(crate) fn placed(dir: &WorkingDir, space: usize) -> Result<(usize, Vec<u8>), u64> {
    let (frames, space) = frames(dir, space)?;
    Ok((space, join(&frames)?))
}

/// A physical pathname as the calling process names it from its root
/// directory, and whether it is below that root. One outside is shown whole,
/// as a black-box run on Linux after chroot(2) shows.
pub(crate) fn shown_path(path: Vec<u8>) -> (Vec<u8>, bool) {
    let root = match try_current_dirs() {
        Ok((_, WorkingDir::Root)) => return (path, true),
        Ok((_, root)) => physical_path(&root),
        Err(errno) => Err(errno),
    };
    let Ok(root) = root else { return (path, false) };
    if root == b"/" {
        return (path, true);
    }
    match path.strip_prefix(root.as_slice()) {
        Some(b"") => (copy_bytes(b"/").unwrap_or(path), true),
        Some(rest) if rest.starts_with(b"/") => match copy_bytes(rest) {
            Ok(rest) => (rest, true),
            Err(_) => (path, false),
        },
        _ => (path, false),
    }
}

/// The physical directory stack of a working directory, retaining each
/// ancestor, and the mount namespace it is in. `space` is that of the process
/// the directory belongs to, whose `/` and virtual names it can be.
/// One that was removed has no pathname: ENOENT.
fn frames<'a>(dir: &WorkingDir, space: usize) -> Result<(Vec<Frame<'a>>, usize), u64> {
    if let WorkingDir::Fs { dir, .. } = dir {
        directory(dir)?;
    }
    frames_with_cache(dir, path_cache::OpenCache::Fill, space)
}

fn frames_with_cache<'a>(
    dir: &WorkingDir,
    cache: path_cache::OpenCache,
    space: usize,
) -> Result<(Vec<Frame<'a>>, usize), u64> {
    match dir {
        WorkingDir::Root => Ok((Vec::new(), space)),
        WorkingDir::Virtual { mount, path } => virtual_frames(*mount, path),
        WorkingDir::User { mount, node, .. } => user_frames(*mount, *node),
        WorkingDir::Fs { mount, dir } => {
            any_directory(cache.attrs(dir.filesystem.as_ref(), dir.ino)?)?;
            ancestry(*mount, dir.clone())
        }
    }
}

/// The frames of the directory that a virtual filesystem looks up as `path`,
/// below where `mount` shows that filesystem. Without that mount the directory
/// is in no namespace: its entries are still found, and `..` above it is not.
fn virtual_frames<'a>(mount: Option<usize>, path: &str) -> Result<(Vec<Frame<'a>>, usize), u64> {
    let split = |own: &'static str| {
        let below = path.strip_prefix(own).filter(|below| below.is_empty() || below.starts_with('/'))?;
        (!own.is_empty()).then_some((own, below))
    };
    let shows = |id: usize| split(mounts::virtual_name(mounts::virtual_kind(id)?));
    let shown = mount.and_then(|id| Some((shows(id)?, (id, mounts::attachment(id)?))));
    let ((own, below), attached) = match shown {
        Some((names, at)) => (names, Some(at)),
        None => (["/dev", "/proc", "/sys"].into_iter().find_map(split).ok_or(ENOENT as u64)?, None),
    };
    let (mut frames, space, id, name) = match attached {
        Some((id, mounts::Attachment::On((on, ino), name))) => {
            let space = mounts::space_of(on).ok_or(ENOENT as u64)?;
            // The namespace's root has no frame, and needs no filesystem call.
            let (frames, space) = if mounts::root_of(space) == Some((on, ino)) {
                (Vec::new(), space)
            } else {
                ancestry(Mount(on), mounts::filesystem(on)?.open(ino)?)?
            };
            (frames, space, id, name)
        }
        // On the root of the namespace, which has no name.
        Some((id, mounts::Attachment::Root(space))) => (Vec::new(), space, id, Vec::new()),
        None => (Vec::new(), usize::MAX, usize::MAX, copy_bytes(&own.as_bytes()[1..])?),
    };
    frames.try_reserve(1).map_err(|_| 12u64)?;
    frames.push(Frame { name: Cow::Owned(name), node: Node::Virtual(Some((id, own))), pin: None });
    for name in below.split('/').filter(|name| !name.is_empty()) {
        frames.try_reserve(1).map_err(|_| 12u64)?;
        frames.push(Frame {
            name: Cow::Owned(copy_bytes(name.as_bytes())?),
            node: Node::Virtual(None),
            pin: None,
        });
    }
    Ok((frames, space))
}

/// Reconstruct daemon ancestry by node id, then attach its covered mount point. A detached
/// mount covers nothing: it is the root of a namespace of its own, as for `ancestry`.
fn user_frames<'a>(mount: u64, mut node: u64) -> Result<(Vec<Frame<'a>>, usize), u64> {
    let _on = mounts::pin(mount as usize)?;
    let mut children = Vec::new();
    let mut length = 0;
    while node != ufs_abi::payload::ROOT {
        let (parent, name) = super::ufs::path::parent(mount, node)?;
        length += name.len() + 1;
        if length >= PATH_MAX { return Err(ENAMETOOLONG as u64); }
        children.try_reserve(1).map_err(|_| 12u64)?;
        children.push(Frame { name: Cow::Owned(name), node: Node::User(mount, node), pin: None });
        node = parent;
    }
    let Some((id, ino)) = mounts::covered_directory(mount as usize) else {
        children.reverse();
        return Ok((children, mounts::space_of(mount as usize).ok_or(ENOENT as u64)?));
    };
    let native = Mount(id);
    let (mut stack, space) = ancestry(native, mounts::filesystem(native.0)?.open(ino)?)?;
    let point = stack.last_mut().ok_or(EIO as u64)?;
    point.node = Node::User(mount, ufs_abi::payload::ROOT);
    point.pin = None;
    stack.try_reserve(children.len()).map_err(|_| 12u64)?;
    stack.extend(children.into_iter().rev());
    Ok((stack, space))
}
