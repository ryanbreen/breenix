//! tmpfs(5): a filesystem whose contents live in memory and are discarded
//! when it is unmounted.
//!
//! One sleeping lock per filesystem covers its inodes, names, and file pages.
//! A file's pages are its own frames (`pages`); the page cache holds copies
//! only for mappings and exec (`CachePolicy::MappedOnly`), so a write updates
//! both, a read lays the cached copy over the file's, and a store through a
//! shared mapping reaches the file's frames at msync or from the service
//! thread. An inode number is a slot and is used again after its file goes; an
//! incarnation number tells its uses apart.
//!
//! Limits of this implementation: frames are not swapped, huge= and mpol=
//! are refused, and stores through a mapping of a hole are kept even when they
//! take the filesystem past size=, since they cannot fail once the store has
//! happened.
use crate::fs::{
    attrs::{posix_acl::Acl, InodeAttrs, Kgid, Kuid, MountFlags},
    errno::Errno,
    permissions::Credentials,
    vfs::{
        falloc,
        mount_request::{tmpfs_options, TmpfsOptions},
        Xattr,
        DirEnt, DirName, FileSize, FileSystem, LinkCheck, MappingIo, NewNode, NodeAttrs, NodeKind, NodeTimes,
        Remove, RenameCheck, RenameMode, SetAttr, StatFs, Timestamp, VNode, WriteBytes, WriteError, WriteReq,
        WriteResult,
    },
};
use crate::memory::file_map::{MapState, RemovedFrom, EVICT_BUDGET};
use crate::sync::{SleepRwLock, SleepWriteGuard};
use crate::syscall::errno::*;
use alloc::{
    boxed::Box,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

mod attributes;
mod dir;
mod pages;
mod service;

use attributes::Attributes;
use dir::Dir;
use pages::{Pages, PAGE};

/// statfs(2), TMPFS_MAGIC.
const MAGIC: u64 = 0x0102_1994;
const ROOT: u64 = 1;
const NAME_MAX: usize = 255;
/// An `off_t` is signed (POSIX sys/types.h).
const MAX_SIZE: u64 = i64::MAX as u64;

/// What an inode's open handles share with it, reachable without the lock.
struct Live {
    opens: AtomicUsize,
    /// Those of `opens` that are removed directories, which keep the one that
    /// they were in.
    below: AtomicUsize,
    unlinked: AtomicBool,
    /// The last read, and the last write through a FIFO or socket, in
    /// nanoseconds since the epoch; 0 when the inode's own times are newer.
    /// These are recorded where the lock may not be taken.
    read_at: AtomicU64,
    write_at: AtomicU64,
}

/// What the service thread owes this filesystem.
struct Work {
    orphans: AtomicBool,
    mappings: AtomicBool,
}

/// A VNode's hold on its inode. The last one of an unlinked inode leaves the
/// pages for the next change or the service thread: a handle can be dropped
/// where the filesystem's lock may not be taken.
struct Handle {
    live: Arc<Live>,
    work: Arc<Work>,
    /// False for the service thread's own handles, which keep no inode.
    counts: bool,
    /// It is a removed directory's, one of `Live::below`.
    below: bool,
}

impl Drop for Handle {
    fn drop(&mut self) {
        if self.counts
            && self.live.opens.fetch_sub(1, Ordering::SeqCst) == 1
            && self.live.unlinked.load(Ordering::SeqCst)
        {
            self.work.orphans.store(true, Ordering::Release);
            service::request();
        }
        if self.below {
            self.live.below.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

enum Body {
    Regular(Pages),
    Directory(Dir),
    Symlink(Vec<u8>),
    /// A device node, a FIFO, or a socket.
    Special,
}

struct Node {
    incarnation: u64,
    kind: NodeKind,
    /// The permission bits; `kind` gives the file type.
    mode: u32,
    uid: Kuid,
    gid: Kgid,
    nlink: u64,
    rdev: u64,
    times: NodeTimes,
    body: Body,
    attributes: Attributes,
    size: Arc<FileSize>,
    live: Arc<Live>,
    /// The mapped pages of this incarnation, from its first open on.
    map: Option<MapState>,
}

struct State {
    /// Inode `n` is at `n - 1`.
    nodes: Vec<Option<Box<Node>>>,
    /// Free slots, and unlinked inodes a handle still holds. Both have room
    /// for `nodes.len()` entries, so freeing one needs no allocation.
    free: Vec<u64>,
    orphans: Vec<u64>,
    next_incarnation: u64,
    used_pages: u64,
    used_inodes: u64,
    /// What the attributes of all files take, which counts as inodes too.
    attribute_bytes: u64,
    /// 0 for no limit, when physical memory, `ram` pages, is the limit.
    max_pages: u64,
    max_inodes: u64,
    ram: u64,
    /// The root directory's initial mode, uid, and gid, for the options shown.
    root: InodeAttrs,
}

pub struct Tmpfs {
    id: usize,
    read_only: AtomicBool,
    state: SleepRwLock<State>,
    work: Arc<Work>,
    me: spin::Once<Weak<Tmpfs>>,
}

fn no_memory<E>(_: E) -> Errno {
    Errno(ENOMEM)
}

fn now() -> Timestamp {
    let (sec, nsec) = crate::time::get_real_time_ns();
    Timestamp { sec, nsec: nsec as u32 }
}

fn pack(time: Timestamp) -> u64 {
    (time.sec.max(0) as u64).saturating_mul(1_000_000_000).saturating_add(time.nsec.into())
}

fn unpack(ns: u64) -> Timestamp {
    Timestamp { sec: (ns / 1_000_000_000) as i64, nsec: (ns % 1_000_000_000) as u32 }
}

/// The set-ID bits a write by an unprivileged caller clears.
fn content_privilege(mode: u32) -> u32 {
    0o4000 | if mode & 0o0010 != 0 { 0o2000 } else { 0 }
}

/// One directory entry's name (POSIX, "Filename").
fn component(name: &[u8]) -> Result<(), Errno> {
    if name.len() > NAME_MAX {
        return Err(Errno(ENAMETOOLONG));
    }
    if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') || name.contains(&0) {
        return Err(Errno(EINVAL));
    }
    Ok(())
}

fn owned(bytes: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).map_err(no_memory)?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

impl Node {
    fn size(&self) -> u64 {
        self.size.load(Ordering::Acquire)
    }

    fn times(&self) -> NodeTimes {
        let mut times = self.times;
        let read = self.live.read_at.load(Ordering::Acquire);
        let write = self.live.write_at.load(Ordering::Acquire);
        if read != 0 {
            times.atime = unpack(read);
        }
        if write != 0 {
            times.mtime = unpack(write);
            times.ctime = times.mtime;
        }
        times
    }

    /// Move the times recorded without the lock into the inode, before
    /// another change sets them.
    fn settle(&mut self) {
        self.times = self.times();
        self.live.read_at.store(0, Ordering::Release);
        self.live.write_at.store(0, Ordering::Release);
    }

    fn changed(&mut self, contents: bool) {
        self.settle();
        self.times.ctime = now();
        if contents {
            self.times.mtime = self.times.ctime;
        }
    }

    fn attrs(&self, ino: u64) -> NodeAttrs {
        let kind = match self.kind {
            NodeKind::Fifo => 0o010000,
            NodeKind::CharDevice => 0o020000,
            NodeKind::Directory => 0o040000,
            NodeKind::BlockDevice => 0o060000,
            NodeKind::Regular => 0o100000,
            NodeKind::Symlink => 0o120000,
            NodeKind::Socket => 0o140000,
        };
        let pages = match &self.body {
            Body::Regular(pages) => pages.count(),
            _ => 0,
        };
        NodeAttrs {
            ino,
            kind: self.kind,
            attrs: InodeAttrs::of(kind | self.mode, self.uid, self.gid).with_acl(self.attributes.acl),
            nlink: self.nlink,
            size: self.size(),
            blocks: pages * (PAGE / 512),
            rdev: self.rdev,
            times: self.times(),
            flags: 0,
        }
    }

    fn read_now(&self) {
        let now = now();
        if self.times().read_refreshes(now) {
            self.live.read_at.store(pack(now), Ordering::Release);
        }
    }

    fn drop_privilege(&mut self, clear: bool) {
        if clear {
            self.mode &= !content_privilege(self.mode);
        }
    }
}

impl State {
    fn node(&self, ino: u64) -> Result<&Node, Errno> {
        let slot = ino.checked_sub(1).and_then(|at| self.nodes.get(usize::try_from(at).ok()?));
        slot.and_then(Option::as_deref).ok_or(Errno(ENOENT))
    }

    fn node_mut(&mut self, ino: u64) -> Result<&mut Node, Errno> {
        let slot = ino.checked_sub(1).and_then(|at| self.nodes.get_mut(usize::try_from(at).ok()?));
        slot.and_then(Option::as_deref_mut).ok_or(Errno(ENOENT))
    }

    fn dir(&self, ino: u64) -> Result<&Dir, Errno> {
        match self.node(ino)? {
            Node { nlink: 0, .. } => Err(Errno(ENOENT)),
            Node { body: Body::Directory(dir), .. } => Ok(dir),
            _ => Err(Errno(ENOTDIR)),
        }
    }

    fn dir_mut(&mut self, ino: u64) -> Result<&mut Dir, Errno> {
        match self.node_mut(ino)? {
            Node { nlink: 0, .. } => Err(Errno(ENOENT)),
            Node { body: Body::Directory(dir), .. } => Ok(dir),
            _ => Err(Errno(ENOTDIR)),
        }
    }

    fn lookup(&self, dir: u64, name: &[u8]) -> Result<Option<u64>, Errno> {
        component(name)?;
        Ok(self.dir(dir)?.get(name).map(|entry| entry.ino))
    }

    fn attrs(&self, ino: u64) -> Result<NodeAttrs, Errno> {
        Ok(self.node(ino)?.attrs(ino))
    }

    /// The inode an open handle names.
    fn held(&self, node: &VNode) -> Result<&Node, Errno> {
        self.node(node.ino).ok().filter(|held| held.incarnation == node.incarnation).ok_or(Errno(EIO))
    }

    /// A new inode with no name. `add_name` or `release` follows.
    fn create(&mut self, kind: NodeKind, attrs: InodeAttrs, rdev: u64, body: Body) -> Result<u64, Errno> {
        if self.max_inodes != 0 && self.inodes() >= self.max_inodes {
            return Err(Errno(ENOSPC));
        }
        let size = match &body {
            Body::Symlink(target) => target.len() as u64,
            _ => 0,
        };
        let now = now();
        let node = Box::try_new(Node {
            incarnation: self.next_incarnation,
            kind,
            mode: attrs.mode & 0o7777,
            uid: attrs.uid,
            gid: attrs.gid,
            nlink: 0,
            rdev,
            times: NodeTimes { atime: now, mtime: now, ctime: now, btime: Some(now) },
            body,
            attributes: Attributes::default(),
            size: Arc::try_new(FileSize::new(size)).map_err(no_memory)?,
            live: Arc::try_new(Live {
                opens: AtomicUsize::new(0),
                below: AtomicUsize::new(0),
                unlinked: AtomicBool::new(false),
                read_at: AtomicU64::new(0),
                write_at: AtomicU64::new(0),
            })
            .map_err(no_memory)?,
            map: None,
        })
        .map_err(no_memory)?;
        let ino = match self.free.pop() {
            Some(ino) => ino,
            None => {
                self.nodes.try_reserve(1).map_err(no_memory)?;
                let slots = self.nodes.len() + 1;
                // Both lists are shorter than `slots`.
                self.free.try_reserve(slots - self.free.len()).map_err(no_memory)?;
                self.orphans.try_reserve(slots - self.orphans.len()).map_err(no_memory)?;
                self.nodes.push(None);
                slots as u64
            }
        };
        self.nodes[ino as usize - 1] = Some(node);
        self.next_incarnation += 1;
        self.used_inodes += 1;
        Ok(ino)
    }

    /// Give inode `ino` the absent name `name` in `dir`, after the
    /// directory's `reserve`.
    fn add_name(&mut self, dir: u64, name: Vec<u8>, ino: u64) -> Result<(), Errno> {
        let node = self.node_mut(ino)?;
        node.nlink += 1;
        let kind = node.kind;
        if let Body::Directory(new) = &mut node.body {
            // "." is the second link of a directory (POSIX stat's st_nlink).
            new.parent = dir;
            node.nlink += 1;
            self.node_mut(dir)?.nlink += 1;
        }
        self.dir_mut(dir)?.insert(name, ino, kind);
        self.node_mut(dir)?.changed(true);
        Ok(())
    }

    /// Free inode `ino` if it has no link and no handle.
    fn release(&mut self, ino: u64) {
        let Ok(node) = self.node(ino) else { return };
        if node.nlink != 0 {
            return;
        }
        // Set before the count is read: either this sees the last handle go,
        // or that handle sees this and asks for the pass that frees it.
        node.live.unlinked.store(true, Ordering::SeqCst);
        if node.live.opens.load(Ordering::SeqCst) != 0 {
            if !self.orphans.contains(&ino) {
                self.orphans.push(ino);
            }
            return;
        }
        if let Some(node) = self.nodes[ino as usize - 1].take() {
            if let Body::Regular(pages) = &node.body {
                self.used_pages -= pages.count();
            }
            self.attribute_bytes -= node.attributes.cost();
            self.used_inodes -= 1;
            self.free.push(ino);
        }
    }

    /// Free the unlinked inodes whose last handle has gone.
    fn reap(&mut self) {
        let mut at = 0;
        while let Some(&ino) = self.orphans.get(at) {
            if self.node(ino).is_ok_and(|node| node.live.opens.load(Ordering::SeqCst) != 0) {
                at += 1;
            } else {
                self.orphans.swap_remove(at);
                self.release(ino);
            }
        }
    }

    fn regular(&mut self, node: &VNode) -> Result<(&mut Node, u64), Errno> {
        self.held(node)?;
        let limit = if self.max_pages == 0 { self.ram } else { self.max_pages };
        let available = limit.saturating_sub(self.used_pages);
        let node = self.node_mut(node.ino)?;
        match node.kind {
            NodeKind::Regular => Ok((node, available)),
            NodeKind::Directory => Err(Errno(EISDIR)),
            _ => Err(Errno(EINVAL)),
        }
    }

    /// Run `change` on a file's pages, keeping the filesystem's count.
    fn with_pages<R>(&mut self, ino: u64, change: impl FnOnce(&mut Pages) -> R) -> Result<R, Errno> {
        let Body::Regular(pages) = &mut self.node_mut(ino)?.body else { return Err(Errno(EINVAL)) };
        let before = pages.count();
        let result = change(pages);
        let after = pages.count();
        self.used_pages = self.used_pages - before + after;
        Ok(result)
    }

    /// Whether directory `ino` is `above` or below it.
    fn within(&self, mut ino: u64, above: u64) -> bool {
        loop {
            if ino == above {
                return true;
            }
            match self.dir(ino) {
                Ok(dir) if dir.parent != ino => ino = dir.parent,
                _ => return false,
            }
        }
    }
}

impl Tmpfs {
    /// An empty filesystem, for mount table entry `id`, with the limits and
    /// root directory `options` asks for (tmpfs(5)).
    /// `owner` has that directory, unless they name another; its numbers in them are the first
    /// user namespace's.
    pub fn new(id: usize, options: TmpfsOptions, owner: (Kuid, Kgid), read_only: bool) -> Result<Arc<Self>, Errno> {
        let ram = ram_pages();
        // "Set initial permissions of the root directory"; the default is the
        // one a directory anyone may make files in has (POSIX S_ISVTX).
        let root = InodeAttrs::of(
            options.mode.map_or(0o1777, u32::from),
            options.uid.map_or(owner.0, Kuid::stored),
            options.gid.map_or(owner.1, Kgid::stored),
        );
        let mut state = State {
            nodes: Vec::new(),
            free: Vec::new(),
            orphans: Vec::new(),
            next_incarnation: 1,
            used_pages: 0,
            used_inodes: 0,
            attribute_bytes: 0,
            // The defaults are half of physical memory and half its pages.
            max_pages: options.pages.unwrap_or(ram / 2),
            max_inodes: options.inodes.unwrap_or(ram / 2),
            ram,
            root,
        };
        let made = state.create(NodeKind::Directory, root, 0, Body::Directory(Dir::new(ROOT)))?;
        state.node_mut(made)?.nlink = 2;
        let work = Arc::try_new(Work { orphans: AtomicBool::new(false), mappings: AtomicBool::new(false) })
            .map_err(no_memory)?;
        let fs = Arc::try_new(Self {
            id,
            read_only: AtomicBool::new(read_only),
            state: SleepRwLock::new(state),
            work,
            me: spin::Once::new(),
        })
        .map_err(no_memory)?;
        fs.me.call_once(|| Arc::downgrade(&fs));
        service::register(&fs)?;
        Ok(fs)
    }

    /// The state for a change, after freeing what closed handles left.
    fn change(&self) -> SleepWriteGuard<'_, State> {
        let mut state = self.state.write();
        if self.work.orphans.swap(false, Ordering::AcqRel) {
            state.reap();
        }
        state
    }

    fn writable(&self) -> Result<(), Errno> {
        if self.read_only.load(Ordering::Acquire) {
            return Err(Errno(EROFS));
        }
        Ok(())
    }

    /// A handle on inode `ino`, which the caller's guard keeps in place.
    fn handle(&self, ino: u64, node: &Node, map: MapState, counts: bool) -> Result<Arc<VNode>, Errno> {
        let me = self.me.get().and_then(Weak::upgrade).ok_or(Errno(EIO))?;
        if counts {
            node.live.opens.fetch_add(1, Ordering::SeqCst);
        }
        let handle = Handle { live: node.live.clone(), work: self.work.clone(), counts, below: false };
        let pin = Arc::try_new(handle).map_err(no_memory)?;
        let vnode = VNode::shared(self.id, ino, node.incarnation, node.size.clone(), node.times(), me, map, pin);
        Arc::try_new(vnode).map_err(no_memory)
    }

    /// `handle`, making the inode's mapping state at its first open.
    fn handle_mut(&self, state: &mut State, ino: u64) -> Result<Arc<VNode>, Errno> {
        let node = state.node_mut(ino)?;
        let map = match &node.map {
            Some(map) => map.clone(),
            None => {
                let me = self.me.get().and_then(Weak::upgrade).ok_or(Errno(EIO))?;
                let map = MapState::new(node.size(), 0, me)?;
                node.map.insert(map).clone()
            }
        };
        self.handle(ino, node, map, true)
    }

    fn open_inode(&self, ino: impl Fn(&State) -> Result<u64, Errno>) -> Result<Arc<VNode>, Errno> {
        {
            let state = self.state.read();
            let ino = ino(&state)?;
            let node = state.node(ino)?;
            if let Some(map) = &node.map {
                return self.handle(ino, node, map.clone(), true);
            }
        }
        let mut state = self.change();
        let ino = ino(&state)?;
        self.handle_mut(&mut state, ino)
    }

    /// Make a file called `name`, which must be absent, and return its inode.
    /// `check` runs once the name is known to be absent; `prepare` runs
    /// before the name appears, and its error frees the inode.
    fn make(
        &self,
        dir: u64,
        name: &[u8],
        check: impl FnOnce(NodeAttrs) -> Result<(NodeKind, InodeAttrs, u64, Body), Errno>,
        prepare: impl FnOnce(&Self, &mut State, u64) -> Result<(), Errno>,
    ) -> Result<u64, Errno> {
        let mut state = self.change();
        if state.lookup(dir, name)?.is_some() {
            return Err(Errno(EEXIST));
        }
        self.writable()?;
        let (kind, attrs, rdev, body) = check(state.attrs(dir)?)?;
        let name = owned(name)?;
        state.dir_mut(dir)?.reserve()?;
        let ino = state.create(kind, attrs, rdev, body)?;
        let added = match prepare(self, &mut state, ino) {
            Ok(()) => state.add_name(dir, name, ino),
            refused => refused,
        };
        if added.is_err() {
            state.release(ino);
        }
        added.map(|()| ino)
    }

    /// One read of the file from `off` into `parts` in turn.
    fn read_parts(
        &self,
        node: &VNode,
        off: u64,
        parts: &mut dyn Iterator<Item = &mut [u8]>,
        atime: bool,
    ) -> Result<usize, Errno> {
        let state = self.state.read();
        let held = state.held(node)?;
        let Body::Regular(pages) = &held.body else {
            return Err(Errno(if held.kind == NodeKind::Directory { EISDIR } else { EINVAL }));
        };
        let mut done = 0;
        for buf in parts {
            let at = off.saturating_add(done as u64);
            let length = held.size().saturating_sub(at).min(buf.len() as u64) as usize;
            pages.read(at, &mut buf[..length]);
            if node.map.overlay(at, &mut buf[..length]).is_err() {
                if done == 0 {
                    return Err(Errno(EIO));
                }
                break;
            }
            done += length;
            if length < buf.len() {
                break;
            }
        }
        if atime && done != 0 && !self.read_only.load(Ordering::Acquire) {
            held.read_now();
        }
        Ok(done)
    }
}

pub fn ram_pages() -> u64 {
    #[cfg(not(test))]
    {
        crate::memory::frame_allocator::memory_stats().total_bytes as u64 / PAGE
    }
    // The host stand-in for a machine: 64 MiB.
    #[cfg(test)]
    {
        16_384
    }
}

impl FileSystem for Tmpfs {
    /// Each operation prepares its pages and its names before the first change.
    fn refuses_unchanged(&self) -> bool { true }
    fn keeps_size(&self) -> bool { true }
    fn kind(&self) -> Result<&'static str, Errno> {
        Ok("tmpfs")
    }

    fn root(&self) -> Result<u64, Errno> {
        Ok(ROOT)
    }

    fn statfs(&self) -> Result<StatFs, Errno> {
        let state = self.change();
        let limit = |max: u64, used: u64| if max == 0 { state.ram.max(used) } else { max };
        let blocks = limit(state.max_pages, state.used_pages);
        let inodes = limit(state.max_inodes, state.inodes());
        let free_blocks = blocks.saturating_sub(state.used_pages);
        Ok(StatFs {
            magic: MAGIC,
            block_size: PAGE,
            blocks,
            free_blocks,
            available_blocks: free_blocks,
            inodes,
            free_inodes: inodes.saturating_sub(state.inodes()),
            max_name_len: NAME_MAX as u64,
            flags: MountFlags { read_only: self.read_only.load(Ordering::Acquire), ..MountFlags::default() },
        })
    }

    /// There is no storage behind the file to bring up to date.
    fn sync(&self) -> Result<(), Errno> {
        Ok(())
    }

    fn check_live(&self) -> Result<(), Errno> {
        Ok(())
    }

    fn shutdown(&self, _name: &str, _deadline: u64) -> Result<(), Errno> {
        Ok(())
    }

    fn read_only(&self) -> Result<bool, Errno> {
        Ok(self.read_only.load(Ordering::Acquire))
    }

    /// tmpfs(5): a remount can change size=, nr_blocks=, and nr_inodes=
    /// "without losing the existing contents", so not below what is in use.
    /// mode=, uid=, and gid= are the root directory's initial values.
    fn remount(&self, read_only: bool, data: &[u8]) -> Result<(), Errno> {
        let options = tmpfs_options(data, ram_pages())?;
        let mut state = self.change();
        let refuses = |limit: Option<u64>, used: u64| limit.is_some_and(|limit| limit != 0 && limit < used);
        if refuses(options.pages, state.used_pages) || refuses(options.inodes, state.inodes()) {
            return Err(Errno(EINVAL));
        }
        state.max_pages = options.pages.unwrap_or(state.max_pages);
        state.max_inodes = options.inodes.unwrap_or(state.max_inodes);
        self.read_only.store(read_only, Ordering::Release);
        Ok(())
    }

    fn super_options(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        let state = self.state.read();
        write!(out, ",size={}k,nr_inodes={},mode={:o}", state.max_pages * (PAGE / 1024), state.max_inodes, state.root.mode)?;
        if state.root.uid != Kuid::ROOT {
            write!(out, ",uid={}", state.root.uid.number())?;
        }
        if state.root.gid != Kgid::ROOT {
            write!(out, ",gid={}", state.root.gid.number())?;
        }
        Ok(())
    }

    fn max_file_size(&self) -> Result<u64, Errno> {
        Ok(MAX_SIZE)
    }

    fn getattr(&self, ino: u64) -> Result<NodeAttrs, Errno> {
        self.state.read().attrs(ino)
    }

    fn setattr(&self, ino: u64, attrs: SetAttr) -> Result<(), Errno> {
        let mut state = self.change();
        let current = state.attrs(ino)?.attrs;
        self.writable()?;
        if attrs.expected.is_some_and(|expected| expected != current) {
            return Err(Errno(EAGAIN));
        }
        let node = state.node_mut(ino)?;
        node.changed(false);
        node.mode = attrs.mode.map_or(node.mode, |mode| u32::from(mode) & 0o7777);
        node.uid = attrs.uid.unwrap_or(node.uid);
        node.gid = attrs.gid.unwrap_or(node.gid);
        node.times.atime = attrs.atime.unwrap_or(node.times.atime);
        node.times.mtime = attrs.mtime.unwrap_or(node.times.mtime);
        Ok(())
    }

    fn open(&self, ino: u64) -> Result<Arc<VNode>, Errno> {
        self.open_inode(|_| Ok(ino))
    }

    fn lookup(&self, dir: u64, name: &[u8]) -> Result<u64, Errno> {
        self.state.read().lookup(dir, name)?.ok_or(Errno(ENOENT))
    }

    fn lookup_open(&self, dir: &VNode, name: &[u8]) -> Result<Arc<VNode>, Errno> {
        self.open_inode(|state| {
            state.held(dir)?;
            state.lookup(dir.ino, name)?.ok_or(Errno(ENOENT))
        })
    }

    fn touch(&self, node: &VNode, read: bool) {
        if self.read_only.load(Ordering::Acquire) {
            return;
        }
        if let Some(handle) = node.pin::<Handle>() {
            let time = if read { &handle.live.read_at } else { &handle.live.write_at };
            time.store(pack(now()), Ordering::Release);
        }
    }

    fn parent(&self, dir: u64) -> Result<u64, Errno> {
        Ok(self.state.read().dir(dir)?.parent)
    }

    fn readdir(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirEnt, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        self.readdir_names(dir, cookie, &mut |entry, next| sink(entry.try_to_owned()?, next))
    }

    fn readdir_names(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        let state = self.state.read();
        let mut reached = cookie;
        for (entry, next) in state.dir(dir)?.from(cookie) {
            if !sink(DirName { ino: entry.ino, kind: entry.kind, name: &entry.name }, next)? {
                break;
            }
            reached = next;
        }
        Ok(reached)
    }

    fn create(&self, dir: u64, name: &[u8], node: NewNode<'_>) -> Result<u64, Errno> {
        let parts = |_| {
            Ok(match node {
                NewNode::Regular { attrs } => (NodeKind::Regular, attrs, 0, Body::Regular(Pages::default())),
                NewNode::Directory { attrs } => (NodeKind::Directory, attrs, 0, Body::Directory(Dir::new(dir))),
                NewNode::Symlink { attrs, target } => {
                    (NodeKind::Symlink, attrs, 0, Body::Symlink(owned(target)?))
                }
                NewNode::CharDevice { attrs, rdev } => (NodeKind::CharDevice, attrs, rdev, Body::Special),
                NewNode::BlockDevice { attrs, rdev } => (NodeKind::BlockDevice, attrs, rdev, Body::Special),
                NewNode::Fifo { attrs } => (NodeKind::Fifo, attrs, 0, Body::Special),
                NewNode::Socket { attrs } => (NodeKind::Socket, attrs, 0, Body::Special),
            })
        };
        self.make(dir, name, parts, |_, _, _| Ok(()))
    }

    fn create_open(
        &self,
        dir: u64,
        name: &[u8],
        kind: NodeKind,
        check: &dyn Fn(NodeAttrs) -> Result<InodeAttrs, Errno>,
        prepare: &mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let parts = |parent| {
            let attrs = check(parent)?;
            match kind {
                NodeKind::Regular => Ok((kind, attrs, 0, Body::Regular(Pages::default()))),
                NodeKind::Socket => Ok((kind, attrs, 0, Body::Special)),
                _ => Err(Errno(EOPNOTSUPP)),
            }
        };
        self.make(dir, name, parts, |fs, state, ino| prepare(fs.handle_mut(state, ino)?)).map(|_| ())
    }

    fn link(&self, ino: u64, dir: u64, name: &[u8], check: &LinkCheck<'_>) -> Result<(), Errno> {
        let mut state = self.change();
        let existing = state.lookup(dir, name)?;
        let source = state.attrs(ino)?;
        check(state.attrs(dir)?, source)?;
        if source.kind == NodeKind::Directory {
            return Err(Errno(EPERM));
        }
        if existing.is_some() {
            return Err(Errno(EEXIST));
        }
        self.writable()?;
        if source.nlink == 0 {
            return Err(Errno(ENOENT));
        }
        let name = owned(name)?;
        state.dir_mut(dir)?.reserve()?;
        state.node_mut(ino)?.changed(false);
        state.add_name(dir, name, ino)
    }

    fn remove(&self, dir: u64, name: &[u8], which: Remove) -> Result<(), Errno> {
        let mut state = self.change();
        let ino = state.lookup(dir, name)?.ok_or(Errno(ENOENT))?;
        let victim = state.attrs(ino)?;
        match (which.directory, victim.kind == NodeKind::Directory) {
            (false, true) => return Err(Errno(EISDIR)),
            (true, false) => return Err(Errno(ENOTDIR)),
            _ => {}
        }
        if ino != which.expected || victim.attrs.uid != which.owner || state.attrs(dir)?.attrs != which.parent {
            return Err(Errno(EAGAIN));
        }
        self.writable()?;
        if which.directory {
            empty(&state, ino)?;
        }
        unlink(&mut state, &self.work, dir, name, ino)
    }

    fn rename(
        &self,
        from_dir: u64,
        from: &[u8],
        to_dir: u64,
        to: &[u8],
        mode: RenameMode,
        check: &RenameCheck<'_>,
    ) -> Result<(), Errno> {
        let mut state = self.change();
        let source = state.lookup(from_dir, from)?.ok_or(Errno(ENOENT))?;
        let victim = state.lookup(to_dir, to)?;
        self.writable()?;
        let source_attrs = state.attrs(source)?;
        let victim_attrs = victim.map(|ino| state.attrs(ino)).transpose()?;
        check(state.attrs(from_dir)?, state.attrs(to_dir)?, source_attrs, victim_attrs)?;
        match (mode, victim) {
            (RenameMode::NoReplace, Some(_)) => return Err(Errno(EEXIST)),
            (RenameMode::Exchange, None) => return Err(Errno(ENOENT)),
            _ => {}
        }
        // POSIX rename: two names of one file are left alone.
        if victim == Some(source) {
            return Ok(());
        }
        let directory = |attrs: NodeAttrs| attrs.kind == NodeKind::Directory;
        // POSIX rename, EINVAL: "the old directory pathname names an ancestor
        // directory of the new directory".
        if directory(source_attrs) && from_dir != to_dir && state.within(to_dir, source) {
            return Err(Errno(EINVAL));
        }
        if mode == RenameMode::Exchange {
            let (Some(other), Some(other_attrs)) = (victim, victim_attrs) else { return Err(Errno(ENOENT)) };
            if directory(other_attrs) && from_dir != to_dir && state.within(from_dir, other) {
                return Err(Errno(EINVAL));
            }
            place(&mut state, from_dir, from, other, other_attrs.kind)?;
            place(&mut state, to_dir, to, source, source_attrs.kind)?;
            reparent(&mut state, source, from_dir, to_dir)?;
            reparent(&mut state, other, to_dir, from_dir)?;
            state.node_mut(other)?.changed(false);
        } else {
            if let (Some(victim), Some(attrs)) = (victim, victim_attrs) {
                match (directory(source_attrs), directory(attrs)) {
                    (true, false) => return Err(Errno(ENOTDIR)),
                    (false, true) => return Err(Errno(EISDIR)),
                    (true, true) => replaceable(&state, victim)?,
                    (false, false) => {}
                }
            }
            let name = owned(to)?;
            state.dir_mut(to_dir)?.reserve()?;
            if let Some(victim) = victim {
                unlink(&mut state, &self.work, to_dir, to, victim)?;
            }
            state.dir_mut(from_dir)?.remove(from);
            state.dir_mut(to_dir)?.insert(name, source, source_attrs.kind);
            reparent(&mut state, source, from_dir, to_dir)?;
        }
        state.node_mut(source)?.changed(false);
        state.node_mut(from_dir)?.changed(true);
        state.node_mut(to_dir)?.changed(true);
        Ok(())
    }

    fn readlink(&self, ino: u64) -> Result<Vec<u8>, Errno> {
        match &self.state.read().node(ino)?.body {
            Body::Symlink(target) => owned(target),
            _ => Err(Errno(EINVAL)),
        }
    }

    fn cached(&self, node: &VNode, first: u64, last: u64) -> Result<crate::fs::vfs::CachedPages, Errno> {
        // The lock is let go between two batches, as in `MapState::counts`.
        const BATCH: usize = 512;
        let (mut at, mut cached) = (first, 0);
        loop {
            let state = self.state.read();
            let Body::Regular(pages) = &state.held(node)?.body else { return Err(Errno(EINVAL)) };
            for _ in 0..BATCH {
                let Some(page) = pages.next(at, true).filter(|page| *page < last) else {
                    // The file's own pages are its only ones, so there is no disk to be behind.
                    return Ok(crate::fs::vfs::CachedPages { cached, ..Default::default() });
                };
                at = page + 1;
                cached += 1;
            }
        }
    }

    /// lseek(2) SEEK_DATA and SEEK_HOLE by the frames the file has.
    fn seek_region(&self, node: &VNode, start: u64, data: bool) -> Result<u64, Errno> {
        let state = self.state.read();
        let held = state.held(node)?;
        let Body::Regular(pages) = &held.body else { return Err(Errno(EINVAL)) };
        let size = held.size();
        if start >= size {
            return Err(Errno(ENXIO));
        }
        // A store through a mapping may not have reached the file's frames:
        // lseek(2) lets the whole file count as data.
        if node.map.has_dirty() {
            return Ok(if data { start } else { size });
        }
        let page = pages.next(start / PAGE, data).map(|page| (page * PAGE).max(start));
        match page {
            Some(at) if at < size => Ok(at),
            _ if data => Err(Errno(ENXIO)),
            _ => Ok(size),
        }
    }

    fn read(&self, node: &VNode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.read_atime(node, off, buf, true)
    }

    fn read_atime(&self, node: &VNode, off: u64, buf: &mut [u8], atime: bool) -> Result<usize, Errno> {
        self.read_parts(node, off, &mut core::iter::once(buf), atime)
    }

    fn read_pieces(&self, node: &VNode, off: u64, pieces: &mut [Vec<u8>], atime: bool) -> Result<usize, Errno> {
        self.read_parts(node, off, &mut pieces.iter_mut().map(Vec::as_mut_slice), atime)
    }

    fn write_from(&self, node: &VNode, req: WriteReq, buf: WriteBytes<'_>) -> Result<WriteResult, WriteError> {
        let mut state = self.change();
        self.writable()?;
        let (held, available) = state.regular(node)?;
        let size = held.size();
        let offset = req.at.offset(size)?;
        if !buf.is_empty() && req.limit != u64::MAX && offset >= req.limit {
            return Err(WriteError::FileSizeLimit);
        }
        let length = (buf.len() as u64).min(req.limit.saturating_sub(offset));
        let limited = length < buf.len() as u64;
        if length == 0 {
            return Ok(WriteResult { offset, bytes: 0, limited });
        }
        let end = offset.checked_add(length).filter(|end| *end <= MAX_SIZE).ok_or(Errno(EFBIG))?;
        // Frames first, as many as fit: a write that meets the limit part way
        // stops there, and fails only if no byte fits (write(2), ENOSPC).
        let (fits, refused) = state.with_pages(node.ino, |pages| {
            let mut available = available;
            for page in offset / PAGE..end.div_ceil(PAGE) {
                let refused = if pages.get(page).is_some() {
                    None
                } else if available == 0 {
                    Some(Errno(ENOSPC))
                } else {
                    available -= 1;
                    pages.allocate(page).err()
                };
                if let Some(errno) = refused {
                    return ((page * PAGE).max(offset) - offset, Some(errno));
                }
            }
            (length, None)
        })?;
        let bytes = buf.slice(0..fits as usize);
        let prepared = match refused {
            Some(errno) if fits == 0 => Err(errno),
            _ => node.map.prepare_write(offset, bytes.len()).map_err(no_memory),
        };
        if let Err(errno) = prepared {
            // Give back the frames past the end that no byte reached.
            state.with_pages(node.ino, |pages| pages.truncate(size))?;
            return Err(errno.into());
        }
        state.with_pages(node.ino, |pages| pages.write(offset, bytes))?;
        let end = offset + fits;
        let held = state.node_mut(node.ino)?;
        if end > size {
            node.resized(end);
        }
        node.map.commit_write(offset, bytes);
        held.changed(true);
        held.drop_privilege(req.clear_setid);
        *node.times.lock() = held.times;
        Ok(WriteResult { offset, bytes: bytes.len(), limited })
    }

    fn fallocate(&self, node: &VNode, mode: u32, offset: u64, len: u64, clear_setid: bool) -> Result<(), Errno> {
        falloc::validate(mode)?;
        let end = offset.checked_add(len).filter(|end| *end <= MAX_SIZE).ok_or(Errno(EFBIG))?;
        let mut state = self.change();
        self.writable()?;
        let (held, available) = state.regular(node)?;
        let size = held.size();
        let grown = if mode & falloc::KEEP_SIZE == 0 { end.max(size) } else { size };
        // fallocate(2): punching or zeroing whole pages discards them; the
        // bytes of a partial page are written with zeros.
        if mode & (falloc::PUNCH_HOLE | falloc::ZERO_RANGE) != 0 {
            let inside = end.min(size);
            let (first, last) = (offset.div_ceil(PAGE), end / PAGE);
            let edges = if first > last {
                [(offset, inside), (0, 0)]
            } else {
                [(offset, (first * PAGE).min(inside)), ((last * PAGE).max(offset), inside)]
            };
            for (low, high) in edges.into_iter().filter(|(low, high)| low < high) {
                node.map.prepare_write(low, (high - low) as usize).map_err(no_memory)?;
                state.with_pages(node.ino, |pages| pages.zero(low, high - low))?;
                node.map.commit_write(low, [0; PAGE as usize][..(high - low) as usize].into());
            }
            if first < last {
                state.with_pages(node.ino, |pages| pages.free(first, last))?;
                node.map.commit_punch(first, last.min(size.div_ceil(PAGE)).max(first));
            }
        }
        if mode & falloc::PUNCH_HOLE == 0 {
            let available = if mode & falloc::ZERO_RANGE != 0 { state.regular(node)?.1 } else { available };
            state.with_pages(node.ino, |pages| {
                let wanted = offset / PAGE..end.div_ceil(PAGE);
                // Refuse before taking a page if the whole range does not fit.
                let missing = wanted.clone().filter(|page| pages.get(*page).is_none()).take(available.saturating_add(1) as usize);
                if missing.count() as u64 > available {
                    return Err(Errno(ENOSPC));
                }
                for page in wanted {
                    pages.allocate(page)?;
                }
                Ok(())
            })??;
        }
        if grown > size {
            node.map.prepare_resize(size, grown).map_err(no_memory)?;
            node.resized(grown);
        }
        let held = state.node_mut(node.ino)?;
        held.changed(true);
        held.drop_privilege(clear_setid);
        *node.times.lock() = held.times;
        Ok(())
    }

    fn preallocate(&self, node: &VNode, offset: u64, len: u64, clear_setid: bool) -> Result<(), Errno> {
        self.fallocate(node, 0, offset, len, clear_setid)
    }

    fn resize(
        &self,
        node: &VNode,
        size: u64,
        clear_setid: bool,
        check: &dyn Fn(NodeAttrs) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let mut state = self.change();
        self.writable()?;
        let (held, _) = state.regular(node)?;
        let before = held.size();
        check(held.attrs(node.ino))?;
        if size > MAX_SIZE {
            return Err(Errno(EFBIG));
        }
        node.map.prepare_resize(before, size).map_err(no_memory)?;
        if size < before {
            state.with_pages(node.ino, |pages| pages.truncate(size))?;
        }
        let held = state.node_mut(node.ino)?;
        node.resized(size);
        held.changed(true);
        held.drop_privilege(clear_setid);
        *node.times.lock() = held.times;
        Ok(())
    }

    fn fsync(&self, _node: &VNode, _data_only: bool) -> Result<(), Errno> {
        Ok(())
    }

    /// Stores through shared mappings, from the page cache's frames to the
    /// file's. A read-only remount does not lose the ones already made.
    fn writeback_pages(&self, node: &VNode, page: u64, bytes: &[u8], _io: &dyn MappingIo) -> Result<(), Errno> {
        let mut state = self.change();
        let size = state.regular(node)?.0.size();
        let last = page + (bytes.len() as u64).div_ceil(PAGE);
        let mut stored = false;
        // A punch or a truncation since the snapshot leaves its pages clean.
        for index in node.map.dirty_indexes(page, last) {
            let length = size.saturating_sub(index * PAGE).min(PAGE) as usize;
            if length == 0 {
                break;
            }
            state.with_pages(node.ino, |pages| {
                pages.allocate(index)?;
                if let Some(frame) = pages.get_mut(index) {
                    // The cache page itself, which has any later write too.
                    node.map.refresh_writeback(index, &mut frame.bytes_mut()[..length]);
                }
                Ok::<(), Errno>(())
            })??;
            stored = true;
        }
        if stored {
            state.node_mut(node.ino)?.changed(true);
        }
        Ok(())
    }

    fn mapping_io(&self, node: &VNode) -> Result<Box<dyn MappingIo>, Errno> {
        self.state.write().regular(node)?;
        let fs = self.me.get().and_then(Weak::upgrade).ok_or(Errno(EIO))?;
        let node = node.share()?;
        Ok(Box::try_new(Transfer { fs, node }).map_err(no_memory)?)
    }

    fn clear_mapping_privilege(&self, node: &VNode) -> Result<(), Errno> {
        let mut state = self.change();
        let (held, _) = state.regular(node)?;
        if held.mode & content_privilege(held.mode) != 0 {
            held.changed(false);
            held.drop_privilege(true);
        }
        Ok(())
    }

    fn request_eviction(&self) {
        self.work.mappings.store(true, Ordering::Release);
        service::request();
    }

    fn xattr_as(&self, ino: u64, op: Xattr<'_>, cred: Option<&Credentials>) -> Result<usize, Errno> {
        self.attribute(ino, op, cred)
    }

    fn posix_acl(&self, ino: u64, default: bool) -> Result<Option<(InodeAttrs, Acl)>, Errno> {
        self.list(ino, default)
    }

    fn inherit_acls(&self, dir: u64, ino: u64, bits: u32) -> Result<(), Errno> {
        self.inherit(dir, ino, bits)
    }
}

/// Whether a rename can replace directory `ino`: empty (ENOTEMPTY), and not
/// "in use by the system" (POSIX rename, EBUSY), which a handle on it means
/// here. A directory removed from it is no such handle.
fn replaceable(state: &State, ino: u64) -> Result<(), Errno> {
    empty(state, ino)?;
    let live = &state.node(ino)?.live;
    let below = live.below.load(Ordering::SeqCst);
    if live.opens.load(Ordering::SeqCst) > below {
        return Err(Errno(EBUSY));
    }
    Ok(())
}

fn empty(state: &State, ino: u64) -> Result<(), Errno> {
    if state.dir(ino)?.is_empty() { Ok(()) } else { Err(Errno(ENOTEMPTY)) }
}

/// Take `name` in `dir`, which names `ino`, away.
fn unlink(state: &mut State, work: &Arc<Work>, dir: u64, name: &[u8], ino: u64) -> Result<(), Errno> {
    state.dir_mut(dir)?.remove(name);
    let parent = state.node(dir)?;
    let (place, above, parent) = (parent.incarnation, parent.map.clone(), parent.live.clone());
    let node = state.node_mut(ino)?;
    node.changed(false);
    if node.kind == NodeKind::Directory {
        node.nlink = 0;
        // For whoever holds it: `..` still leads to `dir`, which is kept for
        // that. A node would keep the filesystem too, which has this one.
        if let Some(map) = node.map.as_ref().filter(|_| node.live.opens.load(Ordering::SeqCst) != 0) {
            let hold: Option<Arc<dyn core::any::Any + Send + Sync>> = if above.is_none_or(|above| map.keeps_above(&above)) {
                parent.opens.fetch_add(1, Ordering::SeqCst);
                parent.below.fetch_add(1, Ordering::SeqCst);
                Arc::try_new(Handle { live: parent, work: work.clone(), counts: true, below: true }).ok().map(|hold| hold as _)
            } else {
                None
            };
            if let Some(from) = RemovedFrom::new(dir, place, name, hold) {
                map.set_removed(from);
            }
        }
        state.node_mut(dir)?.nlink -= 1;
    } else {
        node.nlink -= 1;
    }
    state.node_mut(dir)?.changed(true);
    state.release(ino);
    Ok(())
}

/// Point the existing `name` in `dir` at `ino`.
fn place(state: &mut State, dir: u64, name: &[u8], ino: u64, kind: NodeKind) -> Result<(), Errno> {
    let entry = state.dir_mut(dir)?.get_mut(name).ok_or(Errno(ENOENT))?;
    entry.ino = ino;
    entry.kind = kind;
    Ok(())
}

/// A directory that moved between parents takes its ".." link along.
fn reparent(state: &mut State, ino: u64, from: u64, to: u64) -> Result<(), Errno> {
    if from != to && state.node(ino)?.kind == NodeKind::Directory {
        state.dir_mut(ino)?.parent = to;
        state.node_mut(from)?.nlink -= 1;
        state.node_mut(to)?.nlink += 1;
    }
    Ok(())
}

#[cfg(test)]
impl Tmpfs {
    /// Move a directory without rename's checks, as damage could leave it.
    pub fn misplace(&self, from: u64, name: &[u8], to: u64) {
        let mut state = self.change();
        let ino = state.lookup(from, name).unwrap().unwrap();
        state.dir_mut(from).unwrap().remove(name);
        state.dir_mut(to).unwrap().insert(name.to_vec(), ino, NodeKind::Directory);
        reparent(&mut state, ino, from, to).unwrap();
    }
}

/// The page cache's reads of, and stores to, one file. It excludes no write:
/// `prepare_write` and `commit_write` mark a population that a write overtakes.
struct Transfer {
    fs: Arc<Tmpfs>,
    node: Arc<VNode>,
}

impl MappingIo for Transfer {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn size(&self) -> u64 {
        self.node.size.load(Ordering::Acquire)
    }

    fn read(&self, offset: u64, length: usize) -> Result<Vec<u8>, Errno> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(length).map_err(no_memory)?;
        bytes.resize(length, 0);
        let read = self.read_into(offset, &mut bytes)?;
        bytes.truncate(read);
        Ok(bytes)
    }

    fn read_into(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, Errno> {
        let read = self.fs.read_atime(&self.node, offset, bytes, false)?;
        bytes[read..].fill(0);
        Ok(read)
    }

    fn needs_flush(&self) -> bool {
        true
    }

    /// The file's frames are the storage, so a page written back is clean.
    fn sync(&self, first: u64, last: u64) -> Result<(), Errno> {
        let _state = self.fs.change();
        self.node.map.complete_writeback(first, last);
        Ok(())
    }

    fn publish(&self, bind: &mut dyn FnMut(bool) -> Result<(), Errno>) -> Result<(), Errno> {
        let state = self.fs.state.read();
        state.held(&self.node)?;
        bind(false)
    }
}

impl Tmpfs {
    /// One pass of the owed work: free closed unlinked files, write stores
    /// through mappings to their files, and drop the cache pages no mapping
    /// covers. Returns whether more is owed.
    pub(crate) fn service(&self) -> Result<bool, Errno> {
        let mappings = self.work.mappings.swap(false, Ordering::AcqRel);
        let mut owed = Vec::new();
        {
            let state = self.change();
            if !mappings {
                return Ok(false);
            }
            for (at, node) in state.nodes.iter().enumerate() {
                let Some(node) = node else { continue };
                let Some(map) = &node.map else { continue };
                if map.writeback_pending() || map.eviction_pending() {
                    let room = owed.try_reserve(1).map_err(no_memory);
                    match room.and_then(|()| self.handle(at as u64 + 1, node, map.clone(), false)) {
                        Ok(node) => owed.push(node),
                        Err(error) => {
                            self.work.mappings.store(true, Ordering::Release);
                            return Err(error);
                        }
                    }
                }
            }
        }
        let mut more = false;
        let mut result = Ok(());
        for node in &owed {
            let mut budget = EVICT_BUDGET;
            let wrote = node.map.service_writeback(node, &mut budget);
            let state = self.change();
            // The file may have gone since, and its stores with it.
            if state.held(node).is_err() {
                continue;
            }
            match wrote {
                Ok(again) => more |= again,
                Err(_) => result = Err(Errno(ENOMEM)),
            }
            let mut budget = EVICT_BUDGET;
            more |= node.map.evict(&mut budget);
        }
        if more || result.is_err() {
            self.work.mappings.store(true, Ordering::Release);
        }
        result.map(|()| more)
    }
}
