//! Pathname resolution.
//!
//! Every pathname-taking syscall resolves its pathname here, once, and acts on
//! the result. The walk keeps the stack of physical directories it has entered:
//! a symlink component is expanded in place before any later component is
//! applied, so a `..` after it leaves the directory the link names, not the one
//! the text names.
//!
//! A walk starts at a directory, and not at a pathname of one: `/`, the working
//! directory, or an open one. What is above that directory is found when a `..` asks
//! for it, one step at a time (`walk_stack`). So neither the time nor the memory of a walk
//! depends on how deep it starts, and no whole pathname is put together: PATH_MAX limits
//! the text that one call gives. Only a call that must give a whole pathname, as
//! getcwd(2) does, climbs to the top for it (`Resolved::whole_path`, `Stack::path`), and is
//! ENAMETOOLONG where that is longer than PATH_MAX.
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
//! itself, by climbing its parents, whenever it is needed. A rename of the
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
use crate::fs::vfs::{path_cache, NodeAttrs, NodeKind, VNode};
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
#[path = "walk_stack.rs"]
mod walk_stack;
pub(crate) use namespace_walk::{between_renames, renaming, renaming_served};
use namespace_walk::{
    climb, crossing, namespace_root, own_name, places, Standing, stay_below, virtual_mount, virtual_text,
};
use path_bytes::{copy_bytes, text_path, Names, Pending};
pub use path_bytes::{NAME_MAX, PATH_MAX};
use walk_stack::Stack;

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
    /// The name that the walk looked up last. For an entry of a virtual filesystem, and for a
    /// followed descriptor, it is the absolute pathname that the filesystem has it by. As
    /// text, bytes that are not UTF-8 read as U+FFFD (`text_path`).
    pub(crate) name: P,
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
    /// The name that the walk looked up last.
    pub fn final_name(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or("")
    }
}

impl Resolved<Vec<u8>> {
    /// The exact final directory-entry name, including bytes outside UTF-8.
    pub fn final_name(&self) -> &[u8] {
        self.name.rsplit(|byte| *byte == b'/').next().unwrap_or(&[])
    }

    /// An exact text view for the virtual namespace, without replacement decoding.
    pub fn virtual_path(&self) -> Option<&str> {
        if self.target != Target::Virtual || !self.name.starts_with(b"/") {
            return None;
        }
        core::str::from_utf8(&self.name).ok()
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

    /// Whether the target is an entry of a virtual filesystem, and no directory.
    pub(crate) fn is_virtual_file(&self) -> bool {
        self.target == Target::Virtual
            && core::str::from_utf8(self.name.as_ref()).ok().and_then(virtual_entry) == Some(false)
    }

    /// EROFS for a change of the target, or of its mode, owner, times, or attributes, where the
    /// walk reached it through a read-only mount (mount(2), MS_RDONLY), or a followed
    /// `/proc/<pid>/fd` link's file was opened through one (`FileDescriptor::may_change`).
    pub(crate) fn may_change(&self) -> Result<(), u64> {
        if let Some(fd) = &self.held {
            return fd.may_change();
        }
        let through = match self.target {
            Target::User { mount, .. } => Some(mount as usize),
            _ => self.virtual_mount.or(self.mount().map(|mount| mount.0)),
        };
        through.map_or(Ok(()), |mount| Ok(mounts::may_write(mount)?))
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
        self.entered.is_some() || namespace_walk::is_mount_point(self.target, self.name.as_ref())
    }

    /// The physical absolute pathname of the target, from the top of its mount namespace, or
    /// the one that its virtual filesystem has it by: no symlink, `.` or `..` component, except
    /// a final symlink the resolution did not follow. ENAMETOOLONG for one longer than PATH_MAX.
    pub fn whole_path(&self) -> Result<Vec<u8>, u64> {
        let name = self.name.as_ref();
        if name.starts_with(b"/") {
            return copy_bytes(name);
        }
        let (named, node, pin) = match self.target {
            Target::Absent { mount, parent } => (true, Node::Fs(mount, parent), self.pin.as_ref().or(self.entry_dir.as_ref())),
            Target::Inode { mount, .. } if self.parent != 0 => (true, Node::Fs(mount, self.parent), self.entry_dir.as_ref()),
            Target::Inode { mount, ino, .. } => (false, Node::Fs(mount, ino), self.pin.as_ref()),
            Target::User { mount, parent: Some(parent), .. } => (true, Node::User(mount, parent), None),
            Target::User { mount, node, .. } => (false, Node::User(mount, node), None),
            Target::Virtual => (false, Node::Object(self.entered.ok_or(ENOENT as u64)?), None),
        };
        let mut names = Names::default();
        if named {
            names.push(name)?;
        }
        climb(node, pin.cloned(), None, &mut names)?;
        names.path()
    }

    /// `whole_path` for the place of a mount, which has one that is too long all the same.
    pub(crate) fn mount_path(&self) -> Result<Vec<u8>, u64> {
        match self.whole_path() {
            Err(errno) if errno == ENAMETOOLONG as u64 => Ok(crate::fs::vfs::names::unreachable(self.name.as_ref())?),
            path => path,
        }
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
    pin: Option<&Arc<VNode>>,
    mount: Mount,
    ino: u64,
    component_attrs: Option<NodeAttrs>,
    cache: path_cache::OpenCache,
) -> Result<(Arc<VNode>, NodeAttrs), u64> {
    if let Some(node) = pin.cloned() {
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
        name: Vec::new(),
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
/// top of a mount, a directory of a mount that a rename took something out of,
/// a removed one, and a parent that a mount covers are left to the full walk,
/// which knows what lies above them, and so is every `..` of a caller with a
/// root of its own, which may be where it ends.
fn held_parent(
    start: &WorkingDir,
    cred: &super::permissions::Credentials,
) -> Option<(Arc<VNode>, Mount, NodeAttrs)> {
    let WorkingDir::Fs { mount, dir } = start else { return None };
    if cred.chrooted || mounts::top_of(mount.0).ok()?.ino == dir.ino {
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
        || above == dir.ino || mounts::top_of(mount.0).ok()?.strays
        || mount_view.covers_child((mount.0, above))
    {
        return None;
    }
    Some((node, *mount, attrs))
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
    Ok(Resolved { name: text_path(raw.name, by_name)?, target: raw.target, final_part: raw.final_part,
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
fn mount_of(stack: &Stack<'_>, view: &mounts::NamespaceView) -> Option<usize> {
    let id = |node: &Node| match *node {
        Node::Fs(mount, _) => Some(mount.0),
        Node::User(mount, _) => Some(mount as usize),
        Node::Virtual(mount) => mount.map(|(id, _)| id),
        Node::Object(id) => Some(id),
    };
    let top = || id(&namespace_root(&mounts::Here::new(view, Some(stack.space))));
    stack.frames.iter().rev().find_map(|frame| id(&frame.node)).or_else(top)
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
    let open_cache = mode.open_cache();
    let own = view.space();
    let at = |dir: &WorkingDir, space: usize| Stack::of(dir, space, |id| view.space_of(id));
    // A caller that has changed its root is not led into another namespace,
    // whose directories cannot be below that root.
    let chrooted = !matches!(root, WorkingDir::Root);
    // The directory `/` names, which `..` does not leave.
    let mut root = at(&root, own)?;
    let mut stack = if absolute { root.copy()? } else { at(start, own)? };
    let confined = cred.resolve & (resolve::BENEATH | resolve::IN_ROOT) != 0;
    let since = if confined { places() } else { None };
    if confined {
        root = stack.copy()?;
    }
    let limit = root.frames.last().map(|frame| frame.node).filter(|_| confined);
    let mut stepped_up = false;
    // With RESOLVE_NO_XDEV, the mount to stay in.
    let stays = |stack: &Stack<'_>| (cred.resolve & resolve::NO_XDEV != 0).then(|| mount_of(stack, view));
    let first_mount = stays(&stack);
    let mut trailing_slash = path.ends_with(b"/");
    let follow_final = match mode {
        Mode::Lookup { follow, .. } | Mode::OpenDirectory { follow } | Mode::Attributes { follow } => follow || trailing_slash,
        Mode::Entry | Mode::Rename | Mode::Create => false,
    };
    let mut pending = Pending::new(path);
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

    while let Some(name) = pending.pop()? {
        if stays(&stack) != first_mount {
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
            if pending.only().is_some_and(named) {
                lookup_cache = path_cache::OpenCache::FillNames;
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
        let here = mounts::Here::new(view, Some(stack.space));
        let current = stack.top(&here);
        standing.step(view, current)?;
        let virtual_cover = match current {
            Node::Fs(mount, dir) => crossing(view, || here.virtual_cover((mount.0, dir), &name))?,
            _ => None,
        };
        let entering_virtual_mount = virtual_cover.is_some();
        let searched_inode = if entering_virtual_mount && cred.searches_all() {
            None
        } else if let Node::Fs(mount, dir) = current {
            let (node, inode) = walk_node(view, stack.frames.last().and_then(|frame| frame.pin.as_ref()), mount, dir, previous_attrs, parent_cache)?;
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
                if !stack.is_at(&root, view) {
                    stack.step_up(&root, view)?;
                } else if cred.resolve & resolve::BENEATH != 0 {
                    return Err(EXDEV as u64);
                }
                continue;
            }
            // The directory is asked first: it can be none, or not be there.
            _ if name.len() > NAME_MAX => return Err(ENAMETOOLONG as u64),
            _ => final_part = FinalPart::Name,
        }
        match current {
            Node::User(mount, dir) => {
                match super::ufs::path::lookup(mount, dir, &name) {
                    Ok(attr) => {
                        top_is_dir = super::ufs::path::attrs(attr).is_dir();
                        stack.push(name, Node::User(mount, attr.node), None)?;
                    }
                    Err(errno) if errno == ENOENT as u64 && is_final => {
                        if confined {
                            stay_below(limit, &stack.frames, stepped_up, since)?;
                        }
                        return Ok(Some(Resolved { name: owned(name)?, target: Target::User { mount, node: 0, parent: Some(dir) },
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
                let name = own_name(&stack.frames, name)?;
                stack.push(name, Node::Virtual(None), None)?;
                let joined = virtual_text(&stack.frames)?.ok_or(ENOENT as u64)?;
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
                            stack = at(&dir, theirs)?;
                            // As a descriptor's link, below.
                            if chrooted { stack.stays_in(&root)?; }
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
                                any_directory(open_cache.attrs(dir.filesystem.as_ref(), dir.ino)?)?;
                                stack = at(&WorkingDir::Fs { mount: Mount(mount), dir }, own)?;
                                // Reject jumps outside the caller's root before processing '..'.
                                if chrooted { stack.stays_in(&root)?; }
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
                                name: joined,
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
                            .or_else(|| crate::fs::procfs::link_target(path, virtual_mount(&stack.frames)))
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
                    stack.frames.pop();
                    if target.starts_with(b"/") {
                        stack = root.copy()?;
                    }
                    pending.follow(target)?;
                    continue;
                }
                match core::str::from_utf8(&joined).ok().and_then(virtual_entry) {
                    Some(is_dir) => {
                        top_is_dir = is_dir;
                        let on = virtual_mount(&stack.frames).ok_or(ENOENT as u64)?;
                        let mounted = crossing(view, || here.enter_inside(on, &joined))?;
                        if let (Some(entered), Some(last)) = (mounted, stack.frames.last_mut()) {
                            last.node = entered_node(entered);
                        }
                    }
                    None if is_final => {
                        virtual_absent = true;
                        top_is_dir = false;
                    }
                    None => return Err(ENOENT as u64),
                }
            }
            Node::Fs(mount, dir) => {
                if let Some(entered) = virtual_cover {
                    stack.push(name, entered_node(entered), None)?;
                    continue;
                }
                let (parent_node, dir_inode) = searched_inode.ok_or(ENOTDIR as u64)?;
                // The edit does not look for a mount on the file: the caller
                // removes a name the walk has looked up instead.
                if let Some(unlink) = unlink.filter(|_| is_final && !trailing_slash && !here.covers_files()) {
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
                        stay_below(limit, &stack.frames, stepped_up, since)?;
                    }
                    let (pin, entry_dir) = match mode {
                        Mode::Lookup { .. } | Mode::OpenDirectory { .. } | Mode::Attributes { .. } => (Some(parent_node.clone()), None),
                        Mode::Rename => (None, Some(parent_node.clone())),
                        Mode::Create => (None, Some(parent_node.clone())),
                        Mode::Entry => (None, Some(parent_node.clone())),
                    };
                    return Ok(Some(Resolved {
                        name: owned(name)?,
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
                        // A file is mounted on a file only.
                        top_is_dir = inode.kind == NodeKind::Directory;
                        stack.push(name, entered_node(entered), None)?;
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
                        stack = root.copy()?;
                    }
                    pending.follow(target)?;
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
                stack.push(name, Node::Fs(mount, ino), node)?;
            }
        }
    }

    if trailing_slash && !top_is_dir && !virtual_absent {
        return Err(ENOTDIR as u64);
    }
    if stays(&stack) != first_mount {
        return Err(EXDEV as u64);
    }
    if confined {
        let directories = stack.frames.len() - usize::from(!top_is_dir);
        stay_below(limit, &stack.frames[..directories], stepped_up, since)?;
    }
    let here = mounts::Here::new(view, Some(stack.space));
    let (mut held, mut entered, mut through, mut parent) = (None, None, None, 0);
    let last = stack.top(&here);
    standing.step(view, last)?;
    let (target, pin, entry_dir) = match last {
        Node::Fs(mount, ino) => {
            let (inode, pin) = match terminal_attrs {
                Some((_, attrs)) => (attrs, None),
                None => {
                    let (node, inode) = walk_node(view, stack.frames.last().and_then(|frame| frame.pin.as_ref()), mount, ino, component_attrs, open_cache)?;
                    if mode.uses_terminal_attrs() || matches!(mode, Mode::OpenDirectory { .. }) {
                        terminal_attrs = Some((node.mount, inode));
                    }
                    let pin = matches!(mode, Mode::Lookup { .. } | Mode::OpenDirectory { .. }).then_some(node);
                    (inode, pin)
                }
            };
            // The final name's directory is the frame below it, on the same
            // filesystem unless the name is a filesystem root.
            let below = stack.below(&here);
            if let Some(Node::Fs(dir_mount, dir)) = below {
                parent = if dir_mount == mount { dir } else { 0 };
            }
            let entry_dir = match (mode, final_part, below) {
                (Mode::Rename | Mode::Entry, FinalPart::Name, Some(Node::Fs(dir_mount, dir)))
                    if dir_mount == mount =>
                {
                    let below = || stack.frames.len().checked_sub(2).and_then(|i| stack.frames[i].pin.clone());
                    Some(match terminal_parent.or_else(below) {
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
            let parent = match stack.below(&here) {
                Some(Node::User(parent_mount, parent)) if parent_mount == mount => Some(parent),
                None if node != ufs_abi::payload::ROOT => Some(super::ufs::path::parent(mount, node)?.0),
                _ => None,
            };
            (Target::User { mount, node, parent }, None, None)
        }
        Node::Virtual(mount) => {
            entered = mount.map(|(id, _)| id);
            through = virtual_mount(&stack.frames);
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
    let name = match virtual_text(&stack.frames)? {
        Some(path) => path,
        None => owned(stack.frames.pop().map_or(Cow::Borrowed(&[]), |last| last.name))?,
    };
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    piece(crate::profile::WORK_ODW_TAIL);
    Ok(Some(Resolved {
        name,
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
/// The edit needs only the directory, its search permission and the name's
/// cover, so it takes them from the held directory itself, without the stack
/// of a walk. A name a virtual filesystem may cover, a name that is not one
/// ordinary component, or an edit the backend declines returns to the full
/// walk.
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
    Some(copy_bytes(name).map(|name| Resolved {
        name,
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

fn owned(name: Cow<'_, [u8]>) -> Result<Vec<u8>, u64> {
    match name {
        Cow::Owned(name) => Ok(name),
        Cow::Borrowed(name) => copy_bytes(name),
    }
}

/// An existing filesystem inode, and the use of its mount.
pub struct FoundFile {
    pub mount: Mount,
    /// Holds the inode while it is read.
    pub node: Arc<VNode>,
    /// Its name, and the inode of the directory that has it.
    pub name: Vec<u8>,
    pub parent: u64,
    _on: Option<MountPin>,
}

/// Resolve `path`, following symlinks, to an existing filesystem inode, as a
/// program loader needs.
pub fn resolve_file(path: &str) -> Result<FoundFile, u64> {
    let Resolved { target, pin, name, parent, on, .. } = resolve_bytes(path.as_bytes(), true)?;
    match target {
        Target::Inode { mount, .. } => Ok(FoundFile { mount, node: pin.ok_or(EIO as u64)?, name, parent, _on: on }),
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
        Target::Virtual => match core::str::from_utf8(resolved.name.as_ref()).ok().and_then(virtual_entry) {
            Some(true) => Ok(WorkingDir::Virtual {
                mount: resolved.virtual_mount,
                path: copy_string(core::str::from_utf8(resolved.name.as_ref()).map_err(|_| ENOENT as u64)?)?,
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
    if let WorkingDir::Fs { dir, .. } = dir {
        directory(dir)?;
    }
    match shown_path(dir)? {
        (path, true) => Ok(path),
        _ => Err(ENOENT as u64),
    }
}

/// The pathname proc_pid_fd(5) and proc_pid_cwd(5) show for a held directory,
/// with " (deleted)" after that of a removed one.
pub(crate) fn shown_dir(dir: &WorkingDir) -> Result<Vec<u8>, u64> {
    let removed = match dir {
        WorkingDir::Fs { dir, .. } => any_directory(dir.filesystem.getattr(dir.ino)?)?.nlink == 0,
        _ => false,
    };
    let (mut path, _) = shown_path(dir)?;
    if removed {
        path.try_reserve_exact(10).map_err(|_| 12u64)?;
        path.extend_from_slice(b" (deleted)");
    }
    Ok(path)
}

/// Where `dir`, the root directory of a process in mount namespace `space`,
/// is: the namespace that holds it, and its pathname there.
pub(crate) fn placed(dir: &WorkingDir, space: usize) -> Result<(usize, Vec<u8>), u64> {
    let stack = Stack::of(dir, space, mounts::space_of)?;
    let (path, _) = stack.path(&Stack { frames: Vec::new(), space: stack.space })?;
    Ok((stack.space, path))
}

/// The calling process's root directory, and the mount namespace it is in.
fn callers_root() -> Result<(Stack<'static>, usize), u64> {
    let cred = super::permissions::Credentials::current(false)?;
    let root = if cred.chrooted { try_current_dirs()?.1 } else { WorkingDir::Root };
    Ok((Stack::of(&root, cred.space, mounts::space_of)?, cred.space))
}

/// The pathname of `dir` as the calling process names it from its root directory, and whether
/// it is below that root. One outside is shown whole, as a black-box run on Linux after
/// chroot(2) shows.
fn shown_path(dir: &WorkingDir) -> Result<(Vec<u8>, bool), u64> {
    let (root, space) = callers_root()?;
    Stack::of(dir, space, mounts::space_of)?.show_names()?.path(&root.show_names()?)
}

/// The pathname of the file that directory `parent` of mount `mount` has as `name`, or with 0
/// for `parent` of the file that the mount shows, from the calling process's root directory if it
/// is below that, or else, or without `shown`, whole.
pub(crate) fn file_path(mount: usize, parent: u64, name: &[u8], shown: bool) -> Result<Vec<u8>, u64> {
    let root = if shown { callers_root()?.0.frames.pop().map(|frame| frame.node) } else { None };
    let mut names = Names::default();
    let mut from = Mount(mount).root_inode();
    if parent != 0 {
        names.push(name)?;
        from = parent;
    }
    climb(Node::Fs(Mount(mount), from), None, root, &mut names)?;
    names.path()
}
