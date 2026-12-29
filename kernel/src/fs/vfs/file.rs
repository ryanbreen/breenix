//! Backend-neutral state retained by an open file. Descriptor positions stay
//! with the caller, so duplicated descriptors can share their position lock.
use super::{DirEnt, DirName, FileSystem, NodeKind, Timestamp, VNode};
use crate::fs::errno::Errno;
use alloc::sync::Arc;
use core::sync::atomic::AtomicU64;

pub struct OpenFile {
    pub fs: Arc<dyn FileSystem>,
    pub node: Arc<VNode>,
    /// The node's writeback error sequence this description last saw: at
    /// open, then after each fsync (docs/plans/e3-page-cache.md 11.6).
    pub wb_seen: AtomicU64,
}

impl OpenFile {
    /// A description of `node`, which has seen the writeback errors so far.
    pub fn new(fs: Arc<dyn FileSystem>, node: Arc<VNode>) -> Self {
        let wb_seen = AtomicU64::new(node.map.wb_err_seq());
        Self { fs, node, wb_seen }
    }

    /// fsync through this description (11.6).
    pub fn fsync(&self, data_only: bool) -> Result<(), Errno> {
        self.fs.fsync_description(&self.node, data_only, &self.wb_seen)
    }

    /// The directory was listed: its access time follows relatime, as that of
    /// a file that was read does.
    pub fn listed(&self) {
        let attrs = match super::path_cache::cached_attrs(&self.node) {
            Some(attrs) => Ok(attrs),
            None => self.fs.getattr(self.node.ino),
        };
        let (sec, nsec) = crate::time::get_real_time_ns();
        if attrs.is_ok_and(|attrs| attrs.times.read_refreshes(super::Timestamp { sec, nsec: nsec as u32 })) {
            self.fs.touch(&self.node, true);
        }
    }

    /// Return the position after the last entry the sink accepted. Positions 0
    /// and 1 name the VFS dots; backend cookies start at 2 (breenfs DIR_INDEX).
    pub fn dirents(
        &self,
        pos: u64,
        emit: &mut dyn FnMut(DirEnt, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        self.dirent_names(pos, &mut |entry, next| emit(entry.try_to_owned()?, next)).map(|listed| listed.next)
    }

    /// `dirents` with each name lent to the sink for its call
    /// (`FileSystem::readdir_names`). A directory removed while this
    /// description holds it is ENOENT at any position (getdents(2)); the C
    /// library's readdir gives its caller the end of the stream.
    pub fn dirent_names(
        &self,
        pos: u64,
        emit: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<Listed, Errno> {
        // Taken first: an edit during the listing makes it differ.
        let end = self.listing_end(pos);
        let (next, ended) = self.fs.list(self.node.ino, pos, emit)?;
        Ok(Listed { next, end: end.filter(|_| ended).map(|end| ListingEnd { position: next, ..end }) })
    }

    fn listing_end(&self, position: u64) -> Option<ListingEnd> {
        let attrs = super::path_cache::cached_attrs(&self.node)?;
        let super::NodeAttrs { nlink, size, times, .. } = attrs;
        Some(ListingEnd { position, nlink, size, mtime: times.mtime, ctime: times.ctime })
    }

    /// Whether a listing from `pos` is still at the end that one found: the
    /// call of getdents64 that returns nothing then needs no search.
    pub fn still_ends(&self, pos: u64, end: ListingEnd) -> bool {
        end.position == pos && self.listing_end(pos) == Some(end)
    }
}

/// A listing's next position, and what shows later that it is the end.
pub struct Listed {
    pub next: u64,
    pub end: Option<ListingEnd>,
}

/// The end of a directory as a listing found it. An entry that is added or
/// removed, and the removal of the directory, change one of its attributes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ListingEnd {
    position: u64,
    nlink: u64,
    size: u64,
    mtime: Timestamp,
    ctime: Timestamp,
}

/// `FileSystem::list` for a backend that supplies the parent and the entries
/// apart.
pub fn list_dots_first<F: FileSystem + ?Sized>(
    fs: &F,
    dir: u64,
    mut pos: u64,
    emit: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
) -> Result<(u64, bool), Errno> {
    if pos < 2 {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::Lap::start();
        // The backend validates that this is a directory before dots escape.
        let parent = fs.parent(dir)?;
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_DENTS_DOTS);
        for (entry, next) in dots(dir, parent, pos) {
            if !emit(entry, next)? {
                return Ok((pos, false));
            }
            pos = next;
        }
    }
    fs.readdir_names(dir, pos.max(2), emit).map(|next| (next, false))
}

/// The dots at and past position `pos`, each with its next position.
pub fn dots(dir: u64, parent: u64, pos: u64) -> impl Iterator<Item = (DirName<'static>, u64)> {
    [(dir, b".".as_slice(), 1), (parent, b"..".as_slice(), 2)]
        .into_iter()
        .filter(move |&(_, _, next)| next > pos)
        .map(|(ino, name, next)| (DirName { ino, kind: NodeKind::Directory, name }, next))
}
