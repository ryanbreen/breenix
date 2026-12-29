//! Backend-neutral state retained by an open file. Descriptor positions stay
//! with the caller, so duplicated descriptors can share their position lock.
use super::{DirEnt, DirName, FileSystem, NodeKind, VNode};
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

    /// The last descriptor of this open closes. What a writer leaves is settled
    /// by the release of the file, so only a reader's file is held for the next
    /// open.
    pub(crate) fn closed(&self, writes: bool) {
        if writes {
            super::path_cache::forget_closed(&self.node);
        } else {
            super::path_cache::keep_closed(&self.node);
        }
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
        self.dirent_names(pos, None, &mut |entry, next| emit(entry.try_to_owned()?, next)).map(|listed| listed.next)
    }

    /// `dirents` with each name lent to the sink for its call
    /// (`FileSystem::readdir_names`), and the end that the listing came to, if
    /// it did. `ended` is the end that the last listing came to: while the
    /// directory is as it was then, one from there needs no search. A directory
    /// removed while this description holds it is ENOENT at any position
    /// (getdents(2)); the C library's readdir gives its caller the end of the
    /// stream.
    pub fn dirent_names(
        &self,
        pos: u64,
        ended: Option<ListingEnd>,
        emit: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<Listed, Errno> {
        // Read first: an edit during the listing makes it differ.
        let version = super::path_cache::directory_version(&self.node);
        let end = version.map(|version| ListingEnd { position: pos, version });
        if end.is_some() && end == ended {
            return Ok(Listed { next: pos, end });
        }
        let (next, ended) = self.fs.list(self.node.ino, pos, emit)?;
        Ok(Listed { next, end: end.filter(|_| ended).map(|end| ListingEnd { position: next, ..end }) })
    }
}

/// A listing's next position, and what shows later that it is the end.
pub struct Listed {
    pub next: u64,
    pub end: Option<ListingEnd>,
}

/// The end of a directory as a listing found it: the position, and the version
/// of the directory. Its attributes would not do, because a rename in it can
/// leave them all as they were and still put an entry past the end.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ListingEnd {
    position: u64,
    version: super::path_cache::DirectoryVersion,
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
