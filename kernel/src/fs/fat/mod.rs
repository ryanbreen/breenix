//! FAT12, FAT16, and FAT32 with long names, as USB sticks and the system
//! partitions of EFI have them, for mount(2)'s type "vfat".
//!
//! One sleeping lock per filesystem covers it all. What a file holds is written
//! when write(2) writes it; tables and directories are changed in memory
//! (`disk`), and reach the disk with fsync(2), sync(2), and umount(2), and a
//! second after the change otherwise, in an order that a power cut may stop
//! anywhere (`table::Volume::commit`). A write updates the page cache's copies,
//! which only mappings and exec use, as in tmpfs.
//!
//! After a write of a table or a directory that failed, the filesystem is
//! read-only and nothing more is written. What the disk lacks stays in memory,
//! and sync(2), fsync(2), and umount(2) say EIO until umount(2) is forced.
//!
//! The format has no inode numbers. A file's is the place of its entry, and
//! while it is open or was used a short time ago it keeps that when the entry
//! moves; a file that comes to the old place gets another one meanwhile.
//!
//! Limits of this implementation: names are UTF-8, short ones are in code page
//! 437, and nothing is discarded.
use crate::block::{claims::Extent, BlockDevice};
use crate::fs::{
    attrs::{InodeAttrs, MountFlags},
    errno::Errno,
    vfs::{
        mount_request::FatOptions, swap_files, DirEnt, DirName, FileSize, FileSystem, LinkCheck, MappingIo, NewNode, NodeAttrs, NodeKind,
        NodeTimes, Remove, RenameCheck, RenameMode, SetAttr, StatFs, Timestamp, VNode, WriteBytes, WriteError,
        WriteReq, WriteResult,
    },
};
use crate::memory::file_map::{sync_range, MapState, RemovedFrom, EVICT_BUDGET};
use crate::sync::{SleepRwLock, SleepWriteGuard};
use crate::syscall::errno::*;
use crate::task::thread::KillCustody;
use alloc::{
    boxed::Box,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

mod dir;
mod disk;
mod entry;
mod name;
mod service;
mod shape;
mod table;
#[cfg(test)]
pub use service::Rounds;

use dir::{Dir, Place, SIZE};
use disk::{buffer, no_memory, Disk, PIECE};
use entry::Entry;
use table::{Chain, Volume};

/// statfs(2), MSDOS_SUPER_MAGIC.
const MAGIC: u64 = 0x4d44;
const ROOT: u64 = 1;
const NAME_MAX: u64 = 255;
/// "The maximum file size is 0xFFFFFFFF bytes" (section 6.4).
const MAX_SIZE: u64 = u32::MAX as u64;
const PAGE: u64 = 4096;
/// Files and directories that nothing holds and that are kept nevertheless,
/// about.
const KEEP: usize = 1024;
/// The runs of clusters that are kept of all files together, about.
const RUNS: usize = 1 << 17;
/// The bits of an inode number above the place of any entry, which tell apart
/// files that came to one place after another.
const LATER: u64 = 1 << 44;

struct Live {
    opens: AtomicUsize,
    /// The last read that the entry does not show, in seconds since the epoch.
    read_at: AtomicU64,
}

struct Handle {
    live: Arc<Live>,
    /// False for the service thread's own handles, which keep nothing.
    counts: bool,
}

impl Drop for Handle {
    fn drop(&mut self) {
        if self.counts && self.live.opens.fetch_sub(1, Ordering::SeqCst) == 1 {
            // A removed file's clusters are free from here on.
            service::request();
        }
    }
}

struct Node {
    ino: u64,
    incarnation: u64,
    /// The directory it is in.
    parent: u64,
    /// Where its entry is; 0 for the root, and for what was removed.
    at: u64,
    slot: u32,
    entry: Entry,
    removed: bool,
    /// The clusters, once they were needed; none for the root of FAT12 and
    /// FAT16, which is `fixed`.
    chain: Option<Chain>,
    fixed: bool,
    dir: Option<Dir>,
    /// How many of the nodes in memory are in it.
    children: u32,
    size: Arc<FileSize>,
    live: Arc<Live>,
    map: Option<MapState>,
    /// `State::clock` at the last use.
    used: u64,
}

struct State {
    volume: Volume,
    /// `noatime` and `sync` are those of the start: `Fat::options` has them as they are.
    options: FatOptions,
    /// By inode number.
    nodes: Vec<Box<Node>>,
    /// How many of them are removed.
    removed: usize,
    /// How many the last `evict` left.
    stayed: usize,
    /// The places of entries whose files have another number, and that.
    moved: Vec<(u64, u64)>,
    clock: u64,
    incarnation: u64,
    /// The root has no entry, and no times but these.
    root: NodeTimes,
    /// Whether it was unmounted when it was mounted here.
    clean: bool,
}

pub struct Fat {
    id: usize,
    extent: Extent,
    stacked: bool,
    read_only: AtomicBool,
    /// An unmount has written the last.
    stopped: AtomicBool,
    failure: AtomicBool,
    /// The options that mount(2) can change. A list of mounts reads them, and `state` can be
    /// held for as long as the disk takes.
    noatime: AtomicBool,
    sync: AtomicU32,
    /// The other options, which stay.
    options: FatOptions,
    mappings: AtomicBool,
    state: SleepRwLock<State>,
    me: spin::Once<Weak<Fat>>,
}

/// The state for a change, in which no kill may cut the thread off.
struct Change<'a> {
    state: SleepWriteGuard<'a, State>,
    _custody: KillCustody,
}

impl core::ops::Deref for Change<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}

impl core::ops::DerefMut for Change<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.state
    }
}

fn now() -> Timestamp {
    let (sec, nsec) = crate::time::get_real_time_ns();
    Timestamp { sec, nsec: nsec as u32 }
}

impl Node {
    fn size(&self) -> u64 {
        self.size.load(Ordering::Acquire)
    }

    fn is_directory(&self) -> bool {
        self.entry.is_directory()
    }

    fn is_held(&self) -> bool {
        self.live.opens.load(Ordering::SeqCst) != 0
    }

    /// Whether the page cache still has work with its pages.
    fn is_mapped(&self) -> bool {
        self.map.as_ref().is_some_and(MapState::needs_service)
    }
}

impl FatOptions {
    fn mode(&self, entry: &Entry) -> u32 {
        if entry.is_directory() {
            return 0o040000 | 0o777 & !self.dmask;
        }
        let mut mode = 0o777 & !self.fmask;
        if entry.attributes() & entry::READ_ONLY != 0 {
            mode &= !0o222;
        }
        if self.showexec && !entry.is_program() {
            mode &= !0o111;
        }
        0o100000 | mode
    }

    fn attrs(&self, entry: &Entry) -> InodeAttrs {
        InodeAttrs::new(self.mode(entry), self.uid, self.gid)
    }
}

impl State {
    fn index(&self, ino: u64) -> Result<usize, Errno> {
        self.nodes.binary_search_by_key(&ino, |node| node.ino).map_err(|_| Errno(ENOENT))
    }

    fn node(&self, ino: u64) -> Result<&Node, Errno> {
        Ok(&self.nodes[self.index(ino)?])
    }

    fn node_mut(&mut self, ino: u64) -> Result<&mut Node, Errno> {
        let at = self.index(ino)?;
        self.clock += 1;
        self.nodes[at].used = self.clock;
        Ok(&mut self.nodes[at])
    }

    /// The node that an open handle names.
    fn held(&self, node: &VNode) -> Result<&Node, Errno> {
        self.node(node.ino).ok().filter(|held| held.incarnation == node.incarnation).ok_or(Errno(EIO))
    }

    fn insert(&mut self, ino: u64, parent: u64, slot: u32, at: u64, entry: Entry, fixed: bool) -> Result<(), Errno> {
        self.nodes.try_reserve(1).map_err(no_memory)?;
        self.incarnation += 1;
        self.clock += 1;
        let size = if entry.is_directory() { 0 } else { entry.size() as u64 };
        let live = Live { opens: AtomicUsize::new(0), read_at: AtomicU64::new(0) };
        let node = Box::try_new(Node {
            ino,
            incarnation: self.incarnation,
            parent,
            at,
            slot,
            entry,
            removed: false,
            chain: None,
            fixed,
            dir: None,
            children: 0,
            size: Arc::try_new(FileSize::new(size)).map_err(no_memory)?,
            live: Arc::try_new(live).map_err(no_memory)?,
            map: None,
            used: self.clock,
        })
        .map_err(no_memory)?;
        let place = self.nodes.partition_point(|node| node.ino < ino);
        self.nodes.insert(place, node);
        if ino != ROOT {
            self.node_mut(parent)?.children += 1;
        }
        Ok(())
    }

    /// Directory `ino` with what is in it.
    fn directory(&mut self, ino: u64) -> Result<(Place<'_>, &mut Dir), Errno> {
        let shown = self.options.shown;
        let at = self.index(ino)?;
        self.clock += 1;
        let node = &mut *self.nodes[at];
        node.used = self.clock;
        if node.removed {
            return Err(Errno(ENOENT));
        }
        if !node.is_directory() {
            return Err(Errno(ENOTDIR));
        }
        if node.chain.is_none() && !node.fixed {
            let chain = self.volume.directory(node.entry.cluster(&self.volume))?;
            if chain.broken {
                return Err(Errno(EIO));
            }
            node.chain = Some(chain);
        }
        let mut place = Place { volume: &mut self.volume, chain: node.chain.as_mut() };
        if node.dir.is_none() {
            node.dir = Some(place.read(shown)?);
        }
        Ok((place, node.dir.as_mut().ok_or(Errno(EIO))?))
    }

    /// The number of the file whose entry is at `at`, if it is in memory.
    fn known(&self, at: u64) -> Option<u64> {
        let natural = at / SIZE;
        if let Some((_, ino)) = self.moved.iter().find(|(place, _)| *place == natural) {
            return Some(*ino);
        }
        self.node(natural).ok().filter(|node| node.at == at).map(|node| node.ino)
    }

    /// The number that a file whose entry is at `at` has, or gets.
    fn number(&self, at: u64) -> u64 {
        self.known(at).unwrap_or_else(|| {
            let mut ino = at / SIZE;
            while self.index(ino).is_ok() {
                ino += LATER;
            }
            ino
        })
    }

    /// Bring item `index` of a directory into memory.
    fn child(&mut self, parent: u64, index: usize) -> Result<u64, Errno> {
        let (mut place, dir) = self.directory(parent)?;
        let slot = dir.items.get(index).ok_or(Errno(EIO))?.slot;
        let (at, entry) = (place.at(slot)?, place.entry(slot)?);
        if let Some(ino) = self.known(at) {
            return Ok(ino);
        }
        let ino = self.number(at);
        self.moved.try_reserve(1).map_err(no_memory)?;
        self.insert(ino, parent, slot, at, entry, false)?;
        if ino != at / SIZE {
            self.moved.push((at / SIZE, ino));
        }
        Ok(ino)
    }

    fn lookup(&mut self, parent: u64, name: &[u8]) -> Result<Option<u64>, Errno> {
        let index = self.find(parent, name)?;
        index.map(|index| self.child(parent, index)).transpose()
    }

    fn find(&mut self, parent: u64, name: &[u8]) -> Result<Option<usize>, Errno> {
        let shown = self.options.shown;
        let (mut place, dir) = self.directory(parent)?;
        if name.is_empty() || name == b"." || name == b".." {
            return Err(Errno(EINVAL));
        }
        let Ok(name) = name::wanted(name) else { return Ok(None) };
        place.find(dir, name, shown)
    }

    /// The entry of `ino` moved to `slot` of directory `parent`. The caller has
    /// made room in `moved`.
    fn relocate(&mut self, ino: u64, parent: u64, slot: u32, at: u64) -> Result<(), Errno> {
        let node = self.node_mut(ino)?;
        let before = core::mem::replace(&mut node.parent, parent);
        (node.slot, node.at) = (slot, at);
        self.moved.retain(|(place, moved)| *moved != ino && *place != at / SIZE);
        if ino != at / SIZE {
            self.moved.push((at / SIZE, ino));
        }
        if before != parent {
            self.node_mut(before)?.children -= 1;
            self.node_mut(parent)?.children += 1;
        }
        Ok(())
    }

    /// Put what is known of `ino` into its entry.
    fn store(&mut self, ino: u64) -> Result<(), Errno> {
        let at = self.index(ino)?;
        let node = &mut *self.nodes[at];
        if node.at == 0 {
            return Ok(());
        }
        if !node.is_directory() {
            let first = node.chain.as_ref().filter(|chain| !chain.broken).map(Chain::first);
            node.entry.set_size(node.size.load(Ordering::Acquire) as u32);
            node.entry.set_cluster(first.unwrap_or(node.entry.cluster(&self.volume)));
        }
        self.volume.set_entry(node.at, &node.entry)
    }

    /// Note a change of a file or a directory.
    fn changed(&mut self, ino: u64) -> Result<(), Errno> {
        let (now, offset) = (now(), self.options.offset);
        if ino == ROOT {
            (self.root.mtime, self.root.ctime) = (now, now);
            return Ok(());
        }
        let node = self.node_mut(ino)?;
        node.entry.set_written(now, offset);
        node.live.read_at.store(0, Ordering::Release);
        node.entry.set_read(now, offset);
        if !node.is_directory() {
            node.entry.0[11] |= entry::ARCHIVE;
        }
        self.store(ino)
    }

    fn times(&self, node: &Node) -> NodeTimes {
        if node.ino == ROOT {
            return self.root;
        }
        let mut times = node.entry.times(self.options.offset);
        let read = node.live.read_at.load(Ordering::Acquire) as i64;
        if read != 0 {
            let offset = self.options.offset;
            times.atime.sec = (read + offset) / 86_400 * 86_400 - offset;
        }
        times
    }

    /// None while the length of a directory is not known.
    fn attrs_known(&self, ino: u64) -> Result<Option<NodeAttrs>, Errno> {
        let node = self.node(ino)?;
        let cluster = self.volume.shape.cluster as u64;
        let (nlink, size, blocks) = match (&node.dir, &node.chain) {
            _ if node.removed && node.is_directory() => (0, 0, 0),
            (Some(dir), chain) => {
                let size = match chain {
                    Some(chain) => chain.count() as u64 * cluster,
                    None => self.volume.shape.root_entries as u64 * SIZE,
                };
                (2 + dir.subdirectories as u64, size, size)
            }
            (None, _) if node.is_directory() => return Ok(None),
            (None, _) => (!node.removed as u64, node.size(), node.size().next_multiple_of(cluster)),
        };
        Ok(Some(NodeAttrs {
            ino,
            kind: if node.is_directory() { NodeKind::Directory } else { NodeKind::Regular },
            attrs: self.options.attrs(&node.entry),
            nlink,
            size,
            blocks: blocks / 512,
            rdev: 0,
            times: self.times(node),
            flags: 0,
        }))
    }

    fn attrs(&mut self, ino: u64) -> Result<NodeAttrs, Errno> {
        if let Some(attrs) = self.attrs_known(ino)? {
            return Ok(attrs);
        }
        self.directory(ino)?;
        self.attrs_known(ino)?.ok_or(Errno(EIO))
    }

    /// A file's clusters, and the file.
    fn file(&mut self, ino: u64) -> Result<(&mut Volume, &mut Node), Errno> {
        let at = self.index(ino)?;
        self.clock += 1;
        self.nodes[at].used = self.clock;
        if self.nodes[at].is_directory() {
            return Err(Errno(EISDIR));
        }
        if self.nodes[at].chain.is_none() {
            let first = self.nodes[at].entry.cluster(&self.volume);
            let chain = self.volume.chain(first, self.nodes[at].size())?;
            // The table has all of them, and those of others can be read again.
            let runs = |node: &Box<Node>| node.chain.as_ref().map_or(0, Chain::runs);
            if chain.runs() + self.nodes.iter().map(runs).sum::<usize>() > RUNS {
                for node in self.nodes.iter_mut().filter(|node| !node.is_directory()) {
                    node.chain = None;
                }
            }
            self.nodes[at].chain = Some(chain);
        }
        Ok((&mut self.volume, &mut self.nodes[at]))
    }

    /// Whether directory `ino` is `above` or below it.
    fn within(&self, mut ino: u64, above: u64) -> bool {
        while ino != above {
            match self.node(ino) {
                Ok(node) if ino != ROOT => ino = node.parent,
                _ => return false,
            }
        }
        true
    }

    /// The entry of `ino` is gone. A handle may still have it.
    fn unlinked(&mut self, ino: u64) -> Result<(), Errno> {
        self.moved.retain(|(_, moved)| *moved != ino);
        let node = self.node_mut(ino)?;
        (node.removed, node.at) = (true, 0);
        let parent = node.parent;
        self.removed += 1;
        self.node_mut(parent)?.children -= 1;
        if self.node(ino)?.is_held() { Ok(()) } else { self.free(ino) }
    }

    /// Give back the clusters of a removed file or directory, and forget it.
    /// Without memory for that, `reap` does it later.
    fn free(&mut self, ino: u64) -> Result<(), Errno> {
        let at = self.index(ino)?;
        let node = &mut self.nodes[at];
        let first = node.entry.cluster(&self.volume);
        let known = match node.chain.take() {
            Some(chain) => Ok(chain),
            None if node.is_directory() => self.volume.directory(first),
            None => self.volume.chain(first, node.size()),
        };
        match known.and_then(|mut chain| self.volume.cut(&mut chain, 0)) {
            Err(Errno(ENOMEM)) => Ok(()),
            done => {
                self.nodes.remove(at);
                self.removed -= 1;
                done
            }
        }
    }

    /// Free the removed files that nobody has open any more.
    fn reap(&mut self) -> Result<(), Errno> {
        if self.removed == 0 {
            return Ok(());
        }
        let mut at = 0;
        while let Some(at_removed) = self.nodes[at..].iter().position(|node| node.removed && !node.is_held()) {
            at += at_removed;
            let (ino, before) = (self.nodes[at].ino, self.nodes.len());
            self.free(ino)?;
            at += (self.nodes.len() == before) as usize;
        }
        Ok(())
    }

    /// Forget nodes that were not used for a while. The directories above one that is in use
    /// stay, so it looks at them all only after `KEEP` more have come.
    fn evict(&mut self) {
        self.stayed = self.stayed.min(self.nodes.len());
        if self.nodes.len() < KEEP * 2 || self.nodes.len() < self.stayed + KEEP {
            return;
        }
        let old = self.clock.saturating_sub(KEEP as u64);
        // A directory goes in a later round than what is in it.
        let mut at = 0;
        while let Some(node) = self.nodes.get(at) {
            let stays = node.ino == ROOT
                || node.used >= old
                || node.children != 0
                || node.removed
                || node.is_held()
                || node.is_mapped()
                || node.live.read_at.load(Ordering::Acquire) != 0;
            if stays {
                at += 1;
                continue;
            }
            let node = self.nodes.remove(at);
            self.moved.retain(|(_, moved)| *moved != node.ino);
            if let Ok(parent) = self.index(node.parent) {
                self.nodes[parent].children -= 1;
            }
        }
        self.stayed = self.nodes.len();
    }

    /// Everything that is only in memory goes to the device.
    fn write_back(&mut self) -> Result<(), Errno> {
        let offset = self.options.offset;
        for at in 0..self.nodes.len() {
            let node = &mut *self.nodes[at];
            let read = node.live.read_at.swap(0, Ordering::AcqRel);
            if read != 0 && node.at != 0 {
                node.entry.set_read(Timestamp { sec: read as i64, nsec: 0 }, offset);
                self.volume.set_entry(node.at, &node.entry)?;
            }
        }
        self.volume.commit()
    }

    fn flush(&mut self) -> Result<(), Errno> {
        self.write_back()?;
        self.volume.disk.settle()
    }

    /// Fill bytes `from` to `to` of a file with zeros on the disk.
    fn zero(volume: &mut Volume, chain: &mut Chain, mut from: u64, to: u64) -> Result<(), Errno> {
        while from < to {
            let (at, length) = volume.locate(chain, from)?;
            let count = length.min(to - from);
            volume.disk.zero(at, count)?;
            from += count;
        }
        Ok(())
    }

    /// Make room for a file to be `end` bytes long, and return how long it can
    /// be: less on a full disk.
    fn reserve(&mut self, ino: u64, end: u64) -> Result<u64, Errno> {
        let (volume, node) = self.file(ino)?;
        let chain = node.chain.as_mut().ok_or(Errno(EIO))?;
        if chain.broken {
            return Err(Errno(EIO));
        }
        let cluster = volume.shape.cluster as u64;
        let need = end.div_ceil(cluster) as u32;
        let mut count = chain.count();
        if need > count {
            volume.grow(chain, need, true)?;
            count = chain.count();
            if need > count && count != 0 && self.mend(ino, count - 1)? {
                let (volume, node) = self.file(ino)?;
                let chain = node.chain.as_mut().ok_or(Errno(EIO))?;
                volume.grow(chain, need, true)?;
                count = chain.count();
            }
        }
        Ok(end.min(count as u64 * cluster))
    }

    /// Give a file another cluster `index`, so that what is behind it can change
    /// (`Volume::replace`). False if that needs no other cluster, or none is
    /// free.
    fn mend(&mut self, ino: u64, index: u32) -> Result<bool, Errno> {
        let (volume, node) = self.file(ino)?;
        let from = volume.first_spanning(node.chain.as_mut().ok_or(Errno(EIO))?, index)?;
        for at in from..=index {
            let (volume, node) = self.file(ino)?;
            if !volume.replace(node.chain.as_mut().ok_or(Errno(EIO))?, at)? {
                return Ok(false);
            }
            self.store(ino)?;
        }
        Ok(from <= index)
    }

    /// Give back the clusters that a file does not need. Without memory for
    /// that it keeps them until it is cut or removed.
    fn settle(&mut self, ino: u64) -> Result<(), Errno> {
        let done = self.trim(ino);
        if done == Err(Errno(ENOMEM)) { Ok(()) } else { done }
    }

    fn trim(&mut self, ino: u64) -> Result<(), Errno> {
        for again in [false, true] {
            let (volume, node) = self.file(ino)?;
            let need = node.size().div_ceil(volume.shape.cluster as u64) as u32;
            let chain = node.chain.as_mut().ok_or(Errno(EIO))?;
            let last = need.checked_sub(1).filter(|last| *last < chain.count());
            let done = match last {
                Some(last) if volume.keeps_rest(chain, last)? => self.mend(ino, last)?,
                _ => true,
            };
            let (volume, node) = self.file(ino)?;
            volume.cut(node.chain.as_mut().ok_or(Errno(EIO))?, need)?;
            if done || again {
                break;
            }
            // Now there may be a free cluster. If there is none, the file keeps
            // the one or two behind its end until it changes again.
            self.store(ino)?;
            self.volume.commit()?;
        }
        Ok(())
    }

    /// Make a file longer, with zeros.
    fn extend(&mut self, node: &VNode, size: u64) -> Result<(), Errno> {
        let ino = node.ino;
        let before = self.held(node)?.size();
        node.map.prepare_resize(before, size).map_err(no_memory)?;
        let made = self.reserve(ino, size).and_then(|room| {
            if room < size {
                return Err(Errno(ENOSPC));
            }
            let (volume, node) = self.file(ino)?;
            Self::zero(volume, node.chain.as_mut().ok_or(Errno(EIO))?, before, size)
        });
        if made.is_err() {
            self.settle(ino)?;
            return made;
        }
        node.resized(size);
        Ok(())
    }
}

impl Fat {
    /// The filesystem on `device`, for mount table entry `id`.
    pub fn new(id: usize, device: Box<dyn BlockDevice>, options: FatOptions, read_only: bool) -> Result<Arc<Self>, Errno> {
        let (extent, stacked) = (device.extent(), device.stacked());
        let mut volume = Volume::new(Disk::new(device)?)?;
        let clean = volume.is_clean()?;
        if !clean {
            log::warn!("vfat: this filesystem was not unmounted; check it with fsck.fat");
        }
        let mut root = Entry([0; 32]);
        root.0[11] = entry::DIRECTORY;
        let cluster = volume.shape.root_cluster;
        root.set_cluster(cluster);
        let epoch = Timestamp { sec: 0, nsec: 0 };
        let mut state = State {
            volume,
            options,
            nodes: Vec::new(),
            removed: 0,
            stayed: 0,
            moved: Vec::new(),
            clock: 0,
            incarnation: 0,
            root: NodeTimes { atime: epoch, mtime: epoch, ctime: epoch, btime: Some(epoch) },
            clean,
        };
        state.insert(ROOT, ROOT, 0, 0, root, cluster == 0)?;
        // A root that cannot be read is no filesystem.
        state.directory(ROOT)?;
        if !read_only {
            state.volume.set_clean(false)?;
            state.flush()?;
        }
        let fs = Arc::try_new(Self {
            id,
            extent,
            stacked,
            read_only: AtomicBool::new(read_only),
            stopped: AtomicBool::new(false),
            failure: AtomicBool::new(false),
            noatime: AtomicBool::new(options.noatime),
            sync: AtomicU32::new(options.sync),
            options,
            mappings: AtomicBool::new(false),
            state: SleepRwLock::new(state),
            me: spin::Once::new(),
        })
        .map_err(no_memory)?;
        fs.me.call_once(|| Arc::downgrade(&fs));
        service::register(&fs)?;
        Ok(fs)
    }

    fn options(&self) -> FatOptions {
        FatOptions { noatime: self.noatime.load(Ordering::Relaxed), sync: self.sync.load(Ordering::Relaxed), ..self.options }
    }

    /// The state, for more than reading what is in memory.
    fn enter(&self) -> Result<Change<'_>, Errno> {
        let custody = KillCustody::try_enter().ok_or(Errno(EINTR))?;
        Ok(Change { state: self.state.write(), _custody: custody })
    }

    fn writable(&self) -> Result<(), Errno> {
        if self.read_only.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) {
            return Err(Errno(EROFS));
        }
        Ok(())
    }

    /// Run a change of the filesystem. One that meets a table or directory that
    /// makes no sense, or that the disk does not give, is the last: with an
    /// unknown part of it done, nothing more is written over it.
    fn change<R>(&self, change: impl FnOnce(&mut State) -> Result<R, Errno>) -> Result<R, Errno> {
        let mut state = self.enter()?;
        self.writable()?;
        service::request();
        let ready = state.reap().and_then(|()| state.volume.ready());
        state.evict();
        self.checked(&mut state, |state| ready.and_then(|()| change(state)))
    }

    /// After EIO the filesystem is read-only.
    fn checked<R>(&self, state: &mut State, change: impl FnOnce(&mut State) -> Result<R, Errno>) -> Result<R, Errno> {
        let result = change(state);
        if matches!(result, Err(Errno(EIO))) || state.volume.is_stopped() {
            state.volume.stop();
            if !self.failure.swap(true, Ordering::AcqRel) {
                log::error!("vfat: an error in this filesystem or on its disk; it is read-only from here on");
            }
            self.read_only.store(true, Ordering::Release);
        }
        result
    }

    /// Whether the filesystem failed with changes that the disk lacks, which
    /// nothing may call written.
    fn lost(&self) -> Result<(), Errno> {
        if !self.failure.load(Ordering::Acquire) {
            return Ok(());
        }
        let state = self.state.read();
        let dirty = |node: &Box<Node>| node.map.as_ref().is_some_and(MapState::has_dirty);
        if state.volume.owes() || state.nodes.iter().any(dirty) { Err(Errno(EIO)) } else { Ok(()) }
    }

    fn is_held(&self) -> bool {
        self.state.read().nodes.iter().any(|node| node.is_held())
    }

    fn handle(&self, state: &State, node: &Node, map: MapState, counts: bool) -> Result<Arc<VNode>, Errno> {
        let me = self.me.get().and_then(Weak::upgrade).ok_or(Errno(EIO))?;
        if counts {
            node.live.opens.fetch_add(1, Ordering::SeqCst);
        }
        let pin = Arc::try_new(Handle { live: node.live.clone(), counts }).map_err(no_memory)?;
        let times = state.times(node);
        let vnode = VNode::shared(self.id, node.ino, node.incarnation, node.size.clone(), times, me, map, pin);
        Arc::try_new(vnode).map_err(no_memory)
    }

    fn open_in(&self, state: &mut State, ino: u64) -> Result<Arc<VNode>, Errno> {
        let node = state.node_mut(ino)?;
        let map = match &node.map {
            Some(map) => map.clone(),
            None => {
                let me = self.me.get().and_then(Weak::upgrade).ok_or(Errno(EIO))?;
                let map = MapState::new(node.size(), 0, me)?;
                node.map.insert(map).clone()
            }
        };
        self.handle(state, state.node(ino)?, map, true)
    }

    /// Make a file or directory called `name`, which must be absent. `check`
    /// runs once that is known; `prepare` runs before anyone can see the file,
    /// and its error takes it away again.
    fn make(
        &self,
        parent: u64,
        name: &[u8],
        directory: bool,
        check: impl FnOnce(NodeAttrs) -> Result<(), Errno>,
        prepare: impl FnOnce(&Self, &mut State, u64) -> Result<(), Errno>,
    ) -> Result<u64, Errno> {
        {
            // An existing name is EEXIST, also where nothing can be made.
            let mut state = self.enter()?;
            if state.find(parent, name)?.is_some() {
                return Err(Errno(EEXIST));
            }
        }
        self.change(|state| {
            if state.find(parent, name)?.is_some() {
                return Err(Errno(EEXIST));
            }
            check(state.attrs(parent)?)?;
            let name = name::wanted(name)?;
            // Before anything is changed.
            name::units(name)?;
            state.moved.try_reserve(1).map_err(no_memory)?;
            let (options, shown) = (state.options, state.options.shown);
            let mut entry = Entry([0; 32]);
            entry.0[11] = if directory { entry::DIRECTORY } else { entry::ARCHIVE };
            entry.set_made(now(), options.offset);
            let mut chain = Chain::default();
            if directory {
                let above = state.node(parent)?.entry.cluster(&state.volume);
                let volume = &mut state.volume;
                volume.grow(&mut chain, 1, false)?;
                if chain.count() == 0 {
                    return Err(Errno(ENOSPC));
                }
                entry.set_cluster(chain.first());
                let at = volume.shape.place(chain.first());
                dir::begin(volume, at, &entry, if parent == ROOT { 0 } else { above })?;
            }
            let (mut place, dir) = state.directory(parent)?;
            let index = match place.add(dir, name, entry, shown) {
                Ok(index) => index,
                Err(error) => {
                    state.volume.cut(&mut chain, 0)?;
                    return Err(error);
                }
            };
            let made = state.child(parent, index).and_then(|ino| prepare(self, state, ino).map(|()| ino));
            match made {
                Ok(ino) => {
                    state.changed(parent)?;
                    Ok(ino)
                }
                Err(error) => {
                    let (mut place, dir) = state.directory(parent)?;
                    let at = place.at(dir.items.get(index).ok_or(Errno(EIO))?.slot)?;
                    place.remove(dir, index, false)?;
                    match state.known(at) {
                        Some(ino) => state.unlinked(ino)?,
                        None => state.volume.cut(&mut chain, 0)?,
                    }
                    Err(error)
                }
            }
        })
    }

    /// One read of the file from `off` into `parts` in turn.
    fn read_parts(
        &self,
        node: &VNode,
        off: u64,
        parts: &mut dyn Iterator<Item = &mut [u8]>,
        atime: bool,
    ) -> Result<usize, Errno> {
        let state = loop {
            let state = self.state.read();
            match &state.held(node)?.chain {
                Some(chain) if !chain.has_gaps() => break state,
                known => {
                    let gaps = known.is_some();
                    drop(state);
                    let mut state = self.enter()?;
                    state.held(node)?;
                    let (volume, held) = state.file(node.ino)?;
                    if gaps {
                        // What is looked up in the table is for one reader.
                        let size = held.size();
                        let chain = held.chain.as_mut().ok_or(Errno(EIO))?;
                        return fill(node, size, off, parts, &mut |start, bytes| {
                            let (at, length) = volume.locate(chain, start)?;
                            let count = length.min(bytes.len() as u64) as usize;
                            volume.disk.read(at, &mut bytes[..count]).map(|()| count)
                        });
                    }
                }
            }
        };
        let held = state.held(node)?;
        if held.is_directory() {
            return Err(Errno(EISDIR));
        }
        let chain = held.chain.as_ref().ok_or(Errno(EIO))?;
        let done = fill(node, held.size(), off, parts, &mut |start, bytes| {
            let (at, length) = chain.place(&state.volume.shape, start).ok_or(Errno(EIO))?;
            let count = length.min(bytes.len() as u64) as usize;
            state.volume.disk.read(at, &mut bytes[..count]).map(|()| count)
        })?;
        if atime && done != 0 && !self.noatime.load(Ordering::Relaxed) && self.writable().is_ok() {
            // The entry has the day alone.
            let (now, offset) = (now(), state.options.offset);
            if held.live.read_at.load(Ordering::Acquire) == 0 && !held.entry.read_on(now, offset) {
                held.live.read_at.store(now.sec.max(1) as u64, Ordering::Release);
                service::request();
            }
        }
        Ok(done)
    }

    /// Write the stores through mappings to their files, and everything else
    /// that is only in memory to the device. Returns whether more is owed.
    pub(crate) fn service(&self) -> Result<bool, Errno> {
        let mut more = self.write_mapped(false, u64::MAX)?;
        let mut state = self.enter()?;
        if self.writable().is_ok() {
            self.checked(&mut state, |state| state.reap().and_then(|()| state.write_back()))?;
        }
        more |= self.mappings.load(Ordering::Acquire);
        Ok(more)
    }

    /// For every file with stores through mappings that it does not have yet:
    /// `all` of them at once, or as many as one pass of the service may. ETIMEDOUT for
    /// those that are left at the time `until`.
    fn write_mapped(&self, all: bool, until: u64) -> Result<bool, Errno> {
        self.mappings.store(false, Ordering::Release);
        let mut owed = Vec::new();
        {
            let state = self.state.read();
            for node in &state.nodes {
                let Some(map) = &node.map else { continue };
                if map.writeback_pending() || map.eviction_pending() || all && map.has_dirty() {
                    owed.try_reserve(1).map_err(no_memory)?;
                    owed.push(self.handle(&state, node, map.clone(), false)?);
                }
            }
        }
        let mut more = false;
        let mut result = Ok(());
        for node in &owed {
            if let Err(late) = in_time(until) {
                result = Err(late);
                break;
            }
            if all {
                result = result.and(sync_range(node, 0, u64::MAX));
                continue;
            }
            let mut budget = EVICT_BUDGET;
            match node.map.service_writeback(node, &mut budget) {
                Ok(again) => more |= again,
                Err(_) => result = Err(Errno(EIO)),
            }
            more |= node.map.evict(&mut EVICT_BUDGET.clone());
        }
        if more || result.is_err() {
            self.mappings.store(true, Ordering::Release);
        }
        result.map(|()| more)
    }

    /// Write everything and take no more, begun no later than at the time `until`.
    fn stop(&self, until: u64) -> Result<(), Errno> {
        if self.writable().is_err() {
            return self.lost();
        }
        self.write_mapped(true, until)?;
        let mut state = self.enter()?;
        self.checked(&mut state, |state| {
            in_time(until)?;
            state.reap()?;
            // Nobody will free the clusters of a removed file that is still open.
            let clean = state.clean && !state.nodes.iter().any(|node| node.removed);
            // First everything else, then the word that it is.
            state.flush()?;
            state.volume.set_clean(clean)?;
            state.flush()
        })?;
        self.stopped.store(true, Ordering::Release);
        Ok(())
    }

    fn start(&self) -> Result<(), Errno> {
        if self.stopped.load(Ordering::Acquire) {
            let mut state = self.enter()?;
            self.checked(&mut state, |state| {
                state.volume.set_clean(false)?;
                state.flush()
            })?;
            self.stopped.store(false, Ordering::Release);
        }
        Ok(())
    }
}

/// ETIMEDOUT from the time `until` on.
fn in_time(until: u64) -> Result<(), Errno> {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    let now = seconds.saturating_mul(1_000_000_000).saturating_add(nanos);
    if now < until { Ok(()) } else { Err(Errno(ETIMEDOUT)) }
}

/// Read a file of `size` bytes from `off` into `parts` in turn. `read` gives
/// bytes at a place of the file, some of those that it is asked for.
fn fill(
    node: &VNode,
    size: u64,
    off: u64,
    parts: &mut dyn Iterator<Item = &mut [u8]>,
    read: &mut dyn FnMut(u64, &mut [u8]) -> Result<usize, Errno>,
) -> Result<usize, Errno> {
    let mut done = 0;
    for part in parts {
        let start = off.saturating_add(done as u64);
        let wanted = size.saturating_sub(start).min(part.len() as u64) as usize;
        let mut filled = 0;
        while filled < wanted {
            match read(start + filled as u64, &mut part[filled..wanted]) {
                Ok(count) => filled += count,
                Err(error) if done + filled == 0 => return Err(error),
                Err(_) => break,
            }
        }
        if node.map.overlay(start, &mut part[..filled]).is_err() {
            if done == 0 {
                return Err(Errno(EIO));
            }
            break;
        }
        done += filled;
        if filled < part.len() {
            break;
        }
    }
    Ok(done)
}

impl FileSystem for Fat {
    fn keeps_size(&self) -> bool {
        true
    }

    fn kind(&self) -> Result<&'static str, Errno> {
        Ok("vfat")
    }

    fn root(&self) -> Result<u64, Errno> {
        Ok(ROOT)
    }

    fn stacked(&self) -> bool {
        self.stacked
    }

    fn disk(&self) -> Option<usize> {
        Some(self.extent.disk)
    }

    fn extent(&self) -> Option<Extent> {
        Some(self.extent)
    }

    fn statfs(&self) -> Result<StatFs, Errno> {
        let mut state = self.enter()?;
        let free = state.volume.count_free()? as u64;
        Ok(StatFs {
            magic: MAGIC,
            block_size: state.volume.shape.cluster as u64,
            blocks: state.volume.shape.clusters as u64,
            free_blocks: free,
            available_blocks: free,
            inodes: 0,
            free_inodes: 0,
            max_name_len: NAME_MAX,
            flags: MountFlags { read_only: self.read_only()?, ..MountFlags::default() },
        })
    }

    fn sync(&self) -> Result<(), Errno> {
        if self.writable().is_err() {
            return self.lost();
        }
        self.write_mapped(true, u64::MAX)?;
        self.checked(&mut *self.enter()?, |state| state.reap().and_then(|()| state.flush()))
    }

    fn check_live(&self) -> Result<(), Errno> {
        Ok(())
    }

    fn init_service(&self) -> Result<(), Errno> {
        self.start()
    }

    fn unmountable(&self) -> bool {
        true
    }

    /// A file here has no holes: its size is not more than its clusters have.
    fn is_whole(&self, node: &VNode) -> Result<bool, Errno> {
        let attrs = self.getattr(node.ino)?;
        Ok(attrs.blocks.saturating_mul(512) >= attrs.size)
    }

    fn unmounted(&self) {
        service::forget(self);
    }

    fn shutdown(&self, _name: &str, deadline: u64) -> Result<(), Errno> {
        self.stop(deadline)
    }

    fn failure(&self) -> Option<(&'static str, i32)> {
        self.failure.load(Ordering::Acquire).then_some(("vfat", EIO))
    }

    fn read_only(&self) -> Result<bool, Errno> {
        Ok(self.read_only.load(Ordering::Acquire))
    }

    /// The device of a filesystem that was mounted read-only may take no
    /// writes, and one with an error gets none.
    fn remount(&self, read_only: bool, data: &[u8]) -> Result<(), Errno> {
        let options = FatOptions::parse(data, FatOptions { sync: 0, ..self.options() })?;
        if read_only {
            self.stop(u64::MAX)?;
            self.read_only.store(true, Ordering::Release);
        } else if self.read_only.load(Ordering::Acquire) {
            let mut state = self.enter()?;
            if self.failure.load(Ordering::Acquire) || state.volume.disk.device().is_read_only() {
                return Err(Errno(EROFS));
            }
            self.checked(&mut state, |state| {
                state.volume.set_clean(false)?;
                state.flush()
            })?;
            self.stopped.store(false, Ordering::Release);
            self.read_only.store(false, Ordering::Release);
        }
        self.noatime.store(options.noatime, Ordering::Relaxed);
        self.sync.store(options.sync, Ordering::Relaxed);
        Ok(())
    }

    fn sync_flags(&self) -> u32 {
        self.sync.load(Ordering::Relaxed)
    }

    fn super_options(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        self.options().show(out)
    }

    fn max_file_size(&self) -> Result<u64, Errno> {
        Ok(MAX_SIZE)
    }

    fn getattr(&self, ino: u64) -> Result<NodeAttrs, Errno> {
        if let Some(attrs) = self.state.read().attrs_known(ino)? {
            return Ok(attrs);
        }
        self.enter()?.attrs(ino)
    }

    /// The owner, the group, and most of a mode are the mount's. A change of
    /// the owner is refused, and one of the mode is taken for what it says
    /// about writing, or for nothing, as on Linux.
    fn setattr(&self, ino: u64, wanted: SetAttr) -> Result<(), Errno> {
        self.change(|state| {
            let current = state.attrs(ino)?;
            if wanted.expected.is_some_and(|expected| expected != current.attrs) {
                return Err(Errno(EAGAIN));
            }
            let options = state.options;
            let foreign = wanted.uid.is_some_and(|uid| uid.number() != options.uid) || wanted.gid.is_some_and(|gid| gid.number() != options.gid);
            let mode = wanted.mode.map(u32::from);
            if (foreign || mode.is_some_and(|mode| mode & 0o7000 != 0)) && !options.quiet {
                return Err(Errno(EPERM));
            }
            if ino == ROOT {
                state.root.atime = wanted.atime.unwrap_or(state.root.atime);
                state.root.mtime = wanted.mtime.unwrap_or(state.root.mtime);
                return Ok(());
            }
            let node = state.node_mut(ino)?;
            if let Some(mode) = mode.filter(|_| !node.is_directory()) {
                let shown = options.mode(&node.entry);
                let full = 0o222 & !options.fmask;
                if (mode ^ shown) & 0o555 & !options.fmask == 0 {
                    match mode & full {
                        0 => node.entry.0[11] |= entry::READ_ONLY,
                        all if all == full => node.entry.0[11] &= !entry::READ_ONLY,
                        _ => {}
                    }
                }
            }
            if let Some(time) = wanted.atime {
                node.live.read_at.store(0, Ordering::Release);
                node.entry.set_read(time, options.offset);
            }
            if let Some(time) = wanted.mtime {
                node.entry.set_written(time, options.offset);
            }
            state.store(ino)
        })
    }

    fn open(&self, ino: u64) -> Result<Arc<VNode>, Errno> {
        self.open_in(&mut *self.enter()?, ino)
    }

    fn lookup(&self, dir: u64, name: &[u8]) -> Result<u64, Errno> {
        let mut state = self.enter()?;
        state.evict_before(dir);
        state.lookup(dir, name)?.ok_or(Errno(ENOENT))
    }

    fn lookup_open(&self, dir: &VNode, name: &[u8]) -> Result<Arc<VNode>, Errno> {
        let mut state = self.enter()?;
        state.held(dir)?;
        state.evict_before(dir.ino);
        let ino = state.lookup(dir.ino, name)?.ok_or(Errno(ENOENT))?;
        self.open_in(&mut state, ino)
    }

    /// There are no streams here.
    fn touch(&self, _node: &VNode, _read: bool) {}

    fn parent(&self, dir: u64) -> Result<u64, Errno> {
        let state = self.state.read();
        let node = state.node(dir)?;
        if node.removed { Err(Errno(ENOENT)) } else { Ok(node.parent) }
    }

    fn readdir(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirEnt, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        /// The first cookie after those of `.` and `..`, which the VFS adds.
        const FIRST: u64 = 2;
        let mut state = self.enter()?;
        let shown = state.options.shown;
        let mut reached = cookie;
        let start = {
            let (_, dir) = state.directory(dir)?;
            dir.items.partition_point(|item| (item.slot as u64) + FIRST < cookie)
        };
        for index in start.. {
            let (mut place, items) = state.directory(dir)?;
            let Some(item) = items.items.get(index).copied() else { break };
            let Some(directory) = item.directory else { continue };
            let (name, _) = place.name(&item, shown)?;
            let at = place.at(item.slot)?;
            let kind = if directory { NodeKind::Directory } else { NodeKind::Regular };
            let next = item.slot as u64 + FIRST + 1;
            if !sink(DirEnt { ino: state.number(at), kind, name }, next)? {
                break;
            }
            reached = next;
        }
        Ok(reached)
    }

    fn readdir_names(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        self.readdir(dir, cookie, &mut |entry, next| {
            sink(DirName { ino: entry.ino, kind: entry.kind, name: &entry.name }, next)
        })
    }

    fn create(&self, dir: u64, name: &[u8], node: NewNode<'_>) -> Result<u64, Errno> {
        let directory = match node {
            NewNode::Regular { .. } => false,
            NewNode::Directory { .. } => true,
            // The format has neither links nor special files.
            _ => return Err(Errno(EPERM)),
        };
        self.make(dir, name, directory, |_| Ok(()), |_, _, _| Ok(()))
    }

    fn create_open(
        &self,
        dir: u64,
        name: &[u8],
        kind: NodeKind,
        check: &dyn Fn(NodeAttrs) -> Result<InodeAttrs, Errno>,
        prepare: &mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        if kind != NodeKind::Regular {
            return Err(Errno(EPERM));
        }
        let check = |parent| check(parent).map(|_| ());
        self.make(dir, name, false, check, |fs, state, ino| prepare(fs.open_in(state, ino)?)).map(|_| ())
    }

    fn link(&self, ino: u64, dir: u64, name: &[u8], check: &LinkCheck<'_>) -> Result<(), Errno> {
        let mut state = self.enter()?;
        let source = state.attrs(ino)?;
        check(state.attrs(dir)?, source)?;
        Err(Errno(if state.find(dir, name)?.is_some() { EEXIST } else { EPERM }))
    }

    fn remove(&self, dir: u64, name: &[u8], which: Remove) -> Result<(), Errno> {
        self.change(|state| {
            let index = state.find(dir, name)?.ok_or(Errno(ENOENT))?;
            let ino = state.child(dir, index)?;
            let victim = state.attrs(ino)?;
            match (which.directory, victim.kind == NodeKind::Directory) {
                (false, true) => return Err(Errno(EISDIR)),
                (true, false) => return Err(Errno(ENOTDIR)),
                _ => {}
            }
            if ino != which.expected || victim.attrs.uid != which.owner || state.attrs(dir)?.attrs != which.parent {
                return Err(Errno(EAGAIN));
            }
            swap_files::may_unlink(self.id, ino)?;
            if which.directory && !state.directory(ino)?.1.is_empty() {
                return Err(Errno(ENOTEMPTY));
            }
            if which.directory && state.volume.has_going() {
                // What moved out of it has its new name first, and it has one
                // name, which its `..` fits.
                state.volume.commit()?;
            }
            let (mut place, items) = state.directory(dir)?;
            place.remove(items, index, false)?;
            self.leave(state, dir, name, ino)?;
            state.changed(dir)
        })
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
        self.change(|state| {
            let source = state.lookup(from_dir, from)?.ok_or(Errno(ENOENT))?;
            let victim = state.lookup(to_dir, to)?;
            let source_attrs = state.attrs(source)?;
            let victim_attrs = victim.map(|ino| state.attrs(ino)).transpose()?;
            check(state.attrs(from_dir)?, state.attrs(to_dir)?, source_attrs, victim_attrs)?;
            match (mode, victim) {
                (RenameMode::NoReplace, Some(_)) => return Err(Errno(EEXIST)),
                (RenameMode::Exchange, None) => return Err(Errno(ENOENT)),
                _ => {}
            }
            // POSIX rename: two names of one file are left alone, and names that
            // differ in case are two of one.
            if victim == Some(source) {
                return Ok(());
            }
            let directory = |attrs: NodeAttrs| attrs.kind == NodeKind::Directory;
            if directory(source_attrs) && from_dir != to_dir && state.within(to_dir, source) {
                return Err(Errno(EINVAL));
            }
            state.moved.try_reserve(2).map_err(no_memory)?;
            if from_dir != to_dir && directory(source_attrs) && state.volume.pages.owes_at(state.node(source)?.at) {
                // The name that its `..` says is on the disk before another.
                state.volume.commit()?;
            }
            match (victim, victim_attrs) {
                (Some(victim), Some(attrs)) if mode == RenameMode::Exchange => {
                    if directory(attrs) && from_dir != to_dir && state.within(from_dir, victim) {
                        return Err(Errno(EINVAL));
                    }
                    state.exchange(source, victim)?;
                }
                (Some(victim), Some(attrs)) => {
                    match (directory(source_attrs), directory(attrs)) {
                        (true, false) => return Err(Errno(ENOTDIR)),
                        (false, true) => return Err(Errno(EISDIR)),
                        (true, true) if !state.directory(victim)?.1.is_empty() => return Err(Errno(ENOTEMPTY)),
                        _ => {}
                    }
                    if directory(attrs) && state.volume.has_going() {
                        // What moved out of it has its new name first.
                        state.volume.commit()?;
                    }
                    // The old entry leads to the new file, in one sector: no
                    // crash leaves neither. It keeps its name.
                    let (at, slot) = (state.node(victim)?.at, state.node(victim)?.slot);
                    self.leave(state, to_dir, to, victim)?;
                    let item = state.node(source)?.slot;
                    state.relocate(source, to_dir, slot, at)?;
                    state.rename_entry(source, at)?;
                    state.drop_item(from_dir, item)?;
                }
                _ => {
                    let to = name::wanted(to)?;
                    let shown = state.options.shown;
                    let (entry, item) = (state.node(source)?.entry, state.node(source)?.slot);
                    let (mut place, dir) = state.directory(to_dir)?;
                    let index = place.add(dir, to, entry, shown)?;
                    let slot = dir.items[index].slot;
                    let at = place.at(slot)?;
                    state.relocate(source, to_dir, slot, at)?;
                    state.rename_entry(source, at)?;
                    state.drop_item(from_dir, item)?;
                }
            }
            if from_dir != to_dir {
                state.point_up(source, to_dir)?;
                if let Some(victim) = victim.filter(|_| mode == RenameMode::Exchange) {
                    state.point_up(victim, from_dir)?;
                }
            }
            state.changed(from_dir)?;
            state.changed(to_dir)
        })
    }

    fn readlink(&self, _ino: u64) -> Result<Vec<u8>, Errno> {
        Err(Errno(EINVAL))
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

    fn write_from(&self, node: &VNode, req: WriteReq, bytes: WriteBytes<'_>) -> Result<WriteResult, WriteError> {
        swap_files::may_write(self.id, node.ino)?;
        let mut state = self.enter()?;
        self.writable()?;
        self.checked(&mut state, |state| state.reap().and_then(|()| state.volume.ready()))?;
        let size = state.held(node)?.size();
        let offset = req.at.offset(size)?;
        if !bytes.is_empty() && req.limit != u64::MAX && offset >= req.limit {
            return Err(WriteError::FileSizeLimit);
        }
        let length = (bytes.len() as u64).min(req.limit.saturating_sub(offset));
        let limited = length < bytes.len() as u64;
        if length == 0 {
            return Ok(WriteResult { offset, bytes: 0, limited });
        }
        let end = offset.checked_add(length).filter(|end| *end <= MAX_SIZE).ok_or(Errno(EFBIG))?;
        service::request();
        let written = (|| {
            // On a full disk what fits is written, and only nothing is an error.
            let fits = state.reserve(node.ino, end)?.saturating_sub(offset).min(length);
            if fits == 0 {
                return Err(Errno(ENOSPC));
            }
            node.map.prepare_write(offset, fits as usize).map_err(no_memory)?;
            let (volume, held) = state.file(node.ino)?;
            let chain = held.chain.as_mut().ok_or(Errno(EIO))?;
            // The format has no holes.
            State::zero(volume, chain, size, offset)?;
            store(volume, chain, offset, bytes.slice(0..fits as usize))
        })();
        let done = match written {
            Ok(done) => done,
            Err(error) => {
                self.checked(&mut state, |state| state.settle(node.ino))?;
                return Err(error.into());
            }
        };
        let end = offset + done;
        if end > size {
            node.resized(end);
        }
        node.map.commit_write(offset, bytes.slice(0..done as usize));
        self.checked(&mut state, |state| {
            if done < length {
                state.settle(node.ino)?;
            }
            state.changed(node.ino)
        })?;
        *node.times.lock() = state.times(state.node(node.ino)?);
        Ok(WriteResult { offset, bytes: done as usize, limited: limited && done == length })
    }

    /// Clusters can only be reserved by writing zeros into them.
    fn preallocate(&self, node: &VNode, offset: u64, len: u64, _clear_setid: bool) -> Result<(), Errno> {
        swap_files::may_write(self.id, node.ino)?;
        let end = offset.checked_add(len).filter(|end| *end <= MAX_SIZE).ok_or(Errno(EFBIG))?;
        self.change(|state| {
            if end > state.held(node)?.size() {
                state.extend(node, end)?;
            }
            state.changed(node.ino)
        })
    }

    fn resize(
        &self,
        node: &VNode,
        size: u64,
        _clear_setid: bool,
        check: &dyn Fn(NodeAttrs) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        swap_files::may_write(self.id, node.ino)?;
        self.change(|state| {
            let before = state.held(node)?.size();
            check(state.attrs(node.ino)?)?;
            if size > MAX_SIZE {
                return Err(Errno(EFBIG));
            }
            if size > before {
                state.extend(node, size)?;
            } else if size < before {
                node.map.prepare_resize(before, size).map_err(no_memory)?;
                state.file(node.ino)?;
                node.resized(size);
                state.settle(node.ino)?;
            }
            state.changed(node.ino)?;
            *node.times.lock() = state.times(state.node(node.ino)?);
            Ok(())
        })
    }

    fn fsync(&self, node: &VNode, _data_only: bool) -> Result<(), Errno> {
        if node.map.has_dirty() {
            sync_range(node, 0, u64::MAX)?;
        }
        if self.writable().is_err() {
            return if self.failure.load(Ordering::Acquire) { Err(Errno(EIO)) } else { Ok(()) };
        }
        self.checked(&mut *self.enter()?, State::flush)
    }

    fn writeback_pages(&self, node: &VNode, page: u64, bytes: &[u8], _io: &dyn MappingIo) -> Result<(), Errno> {
        let mut state = self.enter()?;
        if self.failure.load(Ordering::Acquire) {
            return Err(Errno(EIO));
        }
        let size = state.held(node)?.size();
        let (volume, held) = state.file(node.ino)?;
        let chain = held.chain.as_mut().ok_or(Errno(EIO))?;
        let last = page + (bytes.len() as u64).div_ceil(PAGE);
        let mut run = buffer(bytes.len())?;
        // A truncation since the snapshot leaves its pages clean.
        let mut dirty = node.map.dirty_indexes(page, last).peekable();
        let mut stored = false;
        while let Some(first) = dirty.next() {
            let mut end = first + 1;
            while dirty.next_if_eq(&end).is_some() {
                end += 1;
            }
            let start = first * PAGE;
            let length = size.saturating_sub(start).min((end - first) * PAGE).min(run.len() as u64) as usize;
            if length == 0 {
                break;
            }
            // The cache pages themselves, which have any later write too.
            node.map.refresh_writeback(first, &mut run[..length]);
            let done = store(volume, chain, start, run[..length].into())?;
            if done < length as u64 {
                return Err(Errno(EIO));
            }
            stored = true;
        }
        drop(dirty);
        if stored { state.changed(node.ino) } else { Ok(()) }
    }

    fn mapping_io(&self, node: &VNode) -> Result<Box<dyn MappingIo>, Errno> {
        self.state.read().held(node)?;
        let fs = self.me.get().and_then(Weak::upgrade).ok_or(Errno(EIO))?;
        let node = node.share()?;
        Ok(Box::try_new(Transfer { fs, node }).map_err(no_memory)?)
    }

    fn clear_mapping_privilege(&self, _node: &VNode) -> Result<(), Errno> {
        Ok(())
    }

    fn request_eviction(&self) {
        self.mappings.store(true, Ordering::Release);
        service::request();
    }
}

/// Write bytes to a file's clusters, which are there, and return how many; an
/// error counts only if it met the first.
fn store(volume: &mut Volume, chain: &mut Chain, offset: u64, bytes: WriteBytes<'_>) -> Result<u64, Errno> {
    let mut copy = match bytes.as_slice() {
        Some(_) => Vec::new(),
        None => buffer(bytes.len().min(PIECE * 4))?,
    };
    let mut done = 0;
    while done < bytes.len() {
        let written = volume.locate(chain, offset + done as u64).and_then(|(at, length)| {
            let count = length.min((bytes.len() - done) as u64) as usize;
            match bytes.as_slice() {
                Some(bytes) => volume.disk.write(at, &bytes[done..done + count]).map(|()| count),
                None => {
                    let count = count.min(copy.len());
                    bytes.copy_to(done, &mut copy[..count]);
                    volume.disk.write(at, &copy[..count]).map(|()| count)
                }
            }
        });
        match written {
            Ok(count) => done += count,
            Err(error) if done == 0 => return Err(error),
            Err(_) => break,
        }
    }
    Ok(done as u64)
}

impl State {
    /// `evict`, but not of the directory that is about to be used.
    fn evict_before(&mut self, dir: u64) {
        if self.node_mut(dir).is_ok() {
            self.evict();
        }
    }

    /// Put the entry of `ino` at its new place, with the name that is there.
    fn rename_entry(&mut self, ino: u64, at: u64) -> Result<(), Errno> {
        let named = self.volume.entry(at)?;
        let node = self.node_mut(ino)?;
        node.entry.0[..11].copy_from_slice(&named.0[..11]);
        node.entry.0[12] = named.0[12];
        if !node.is_directory() {
            node.entry.0[11] |= entry::ARCHIVE;
        }
        self.store(ino)
    }

    /// Take the item with entry `slot` out of a directory, as the last name of a
    /// file that has another one now.
    fn drop_item(&mut self, dir: u64, slot: u32) -> Result<(), Errno> {
        let (mut place, items) = self.directory(dir)?;
        let index = items.items.binary_search_by_key(&slot, |item| item.slot).map_err(|_| Errno(EIO))?;
        place.remove(items, index, true)
    }

    /// Let two names change what they lead to.
    fn exchange(&mut self, one: u64, other: u64) -> Result<(), Errno> {
        let place = |node: &Node| (node.parent, node.slot, node.at, node.is_directory());
        let (first, second) = (place(self.node(one)?), place(self.node(other)?));
        // The smallest thing that a disk writes at once.
        let sector = |at: u64| at / 512;
        let third = if sector(first.2) == sector(second.2) { None } else { Some(self.third_name(one, other)?) };
        for ((dir, slot, ..), directory) in [(first, second.3), (second, first.3)] {
            let (_, items) = self.directory(dir)?;
            let index = items.items.binary_search_by_key(&slot, |item| item.slot).map_err(|_| Errno(EIO))?;
            let item = &mut items.items[index];
            let before = item.directory.replace(directory) == Some(true);
            items.subdirectories = items.subdirectories + directory as u32 - before as u32;
        }
        self.relocate(one, second.0, second.1, second.2)?;
        self.relocate(other, first.0, first.1, first.2)?;
        self.rename_entry(one, second.2)?;
        self.rename_entry(other, first.2)?;
        third.map_or(Ok(()), |slot| self.drop_item(second.0, slot))
    }

    /// Before two files in different sectors change places: give `one` a third
    /// name beside `other`, and let the disk have `other` at the place of `one`,
    /// so that no file is without a name at any time, and no directory with a
    /// `..` that leads to none of its names. Returns the entry of the third name.
    fn third_name(&mut self, one: u64, other: u64) -> Result<u32, Errno> {
        self.volume.commit()?;
        let shown = self.options.shown;
        let (entry, place, home) = (self.node(one)?.entry, self.node(one)?.at, self.node(one)?.parent);
        let (mut swapped, parent) = (self.node(other)?.entry, self.node(other)?.parent);
        let (mut beside, dir) = self.directory(parent)?;
        let mut name = *b"EXCHANGE.000";
        let mut number = 0;
        while beside.find(dir, &name, shown)?.is_some() {
            number += 1;
            if number == 1000 {
                return Err(Errno(EEXIST));
            }
            for (at, unit) in [(9, 100), (10, 10), (11, 1)] {
                name[at] = b'0' + (number / unit % 10) as u8;
            }
        }
        let index = beside.add(dir, &name, entry, shown)?;
        let slot = dir.items[index].slot;
        let mut both = || {
            self.point_up(one, parent)?;
            self.volume.commit()?;
            let named = self.volume.entry(place)?;
            swapped.0[..11].copy_from_slice(&named.0[..11]);
            swapped.0[12] = named.0[12];
            self.volume.set_entry(place, &swapped)?;
            self.point_up(other, home)?;
            self.volume.commit().inspect_err(|_| _ = self.volume.set_entry(place, &named))
        };
        let done = both();
        if let Err(error) = done {
            self.point_up(one, home)?;
            self.point_up(other, parent)?;
            self.drop_item(parent, slot)?;
            return Err(error);
        }
        Ok(slot)
    }

    /// Let the `..` of `ino`, if that is a directory, lead to `parent`, where it
    /// has a name now.
    fn point_up(&mut self, ino: u64, parent: u64) -> Result<(), Errno> {
        if !self.node(ino)?.is_directory() {
            return Ok(());
        }
        let above = if parent == ROOT { 0 } else { self.node(parent)?.entry.cluster(&self.volume) };
        self.directory(ino)?.0.set_parent(above)
    }
}

impl Fat {
    /// The entry `name` in `dir` no longer leads to `ino`. For whoever holds a
    /// directory, `..` still leads to `dir`, which is kept for that.
    fn leave(&self, state: &mut State, dir: u64, name: &[u8], ino: u64) -> Result<(), Errno> {
        let node = state.node(ino)?;
        if let Some(map) = node.map.as_ref().filter(|_| node.is_directory() && node.is_held()) {
            let parent = state.node(dir)?;
            let hold: Option<Arc<dyn core::any::Any + Send + Sync>> =
                if parent.map.as_ref().is_none_or(|above| map.keeps_above(above)) {
                    parent.live.opens.fetch_add(1, Ordering::SeqCst);
                    Arc::try_new(Handle { live: parent.live.clone(), counts: true }).ok().map(|hold| hold as _)
                } else {
                    None
                };
            if let Some(from) = RemovedFrom::new(dir, parent.incarnation, name, hold) {
                map.set_removed(from);
            }
        }
        state.unlinked(ino)
    }
}

/// The page cache's reads of, and stores to, one file, as in tmpfs.
struct Transfer {
    fs: Arc<Fat>,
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
        let mut bytes = buffer(length)?;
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

    fn sync(&self, first: u64, last: u64) -> Result<(), Errno> {
        self.fs.enter()?.flush()?;
        self.node.map.complete_writeback(first, last);
        Ok(())
    }

    fn publish(&self, bind: &mut dyn FnMut(bool) -> Result<(), Errno>) -> Result<(), Errno> {
        let state = self.fs.state.read();
        state.held(&self.node)?;
        bind(false)
    }
}
