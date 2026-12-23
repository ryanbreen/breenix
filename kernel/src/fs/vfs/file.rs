//! Backend-neutral state retained by an open file. Descriptor positions stay
//! with the caller, so duplicated descriptors can share their position lock.
use super::{DirEnt, DirName, FileSystem, NodeKind, VNode};
use crate::fs::errno::Errno;
use crate::syscall::errno::ENOENT;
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

    /// Return the position after the last entry the sink accepted. Positions 0
    /// and 1 name the VFS dots; backend cookies start at 2 (breenfs DIR_INDEX).
    pub fn dirents(
        &self,
        pos: u64,
        emit: &mut dyn FnMut(DirEnt, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        self.dirent_names(pos, &mut |entry, next| emit(entry.try_to_owned()?, next))
    }

    /// `dirents` with each name lent to the sink for its call
    /// (`FileSystem::readdir_names`). A directory removed while this
    /// description holds it has an empty listing, without dots (POSIX rmdir).
    pub fn dirent_names(
        &self,
        pos: u64,
        emit: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        match self.live_dirent_names(pos, emit) {
            Err(Errno(ENOENT)) if self.fs.getattr(self.node.ino)?.nlink == 0 => Ok(pos),
            listed => listed,
        }
    }

    fn live_dirent_names(
        &self,
        mut pos: u64,
        emit: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        if pos < 2 {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let mut lap = crate::profile::Lap::start();
            // The backend validates that this is a directory before dots escape.
            let parent = self.fs.parent(self.node.ino)?;
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::WORK_DENTS_DOTS);
            for (position, ino, name) in [
                (0, self.node.ino, b".".as_slice()),
                (1, parent, b"..".as_slice()),
            ] {
                if pos > position {
                    continue;
                }
                if !emit(DirName { ino, kind: NodeKind::Directory, name }, position + 1)? {
                    return Ok(pos);
                }
                pos = position + 1;
            }
        }
        self.fs.readdir_names(self.node.ino, pos.max(2), emit)
    }
}
