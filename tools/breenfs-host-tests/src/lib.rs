#![cfg_attr(not(test), no_std)]
#![feature(allocator_api)]

extern crate alloc;

#[cfg(not(test))]
extern crate spin_raw as spin;
// Count the spin mutexes taken by the included kernel code in a host replay.
#[cfg(test)]
extern crate self as spin;
#[cfg(test)]
mod counted_mutex;
#[cfg(test)]
pub use {counted_mutex::Mutex, spin_raw::{MutexGuard, Once}};

#[path = "../../../kernel/src/fs/breenfs/abi.rs"]
pub mod abi;
#[path = "../../../kernel/src/fs/breenfs/btree.rs"]
pub mod btree;
#[path = "../../../kernel/src/fs/breenfs/commit.rs"]
pub mod commit;
#[path = "../../../kernel/src/fs/breenfs/commit_policy.rs"]
pub mod commit_policy;
#[path = "../../../kernel/src/fs/breenfs/crc32c.rs"]
pub mod crc32c;
#[path = "../../../kernel/src/fs/breenfs/deferred.rs"]
pub mod deferred;
#[path = "../../../kernel/src/fs/breenfs/format.rs"]
pub mod format;
#[path = "../../../kernel/src/fs/breenfs/node_cache.rs"]
pub mod node_cache;
#[path = "../../../kernel/src/fs/breenfs/recover.rs"]
pub mod recover;
#[path = "../../../kernel/src/fs/breenfs/recovery_service.rs"]
pub mod recovery_service;
#[path = "../../../kernel/src/fs/breenfs/reserve.rs"]
pub mod reserve;
#[path = "../../../kernel/src/fs/breenfs/scrub.rs"]
pub mod scrub;
#[path = "../../../kernel/src/random/siphash.rs"]
pub mod siphash;
#[path = "../../../kernel/src/fs/breenfs/space.rs"]
pub mod space;
#[path = "../../../kernel/src/fs/breenfs/journal.rs"]
pub mod journal;
#[path = "../../../kernel/src/fs/breenfs/journal_apply.rs"]
pub mod journal_apply;
#[path = "../../../kernel/src/fs/breenfs/front.rs"]
pub mod front;
#[path = "../../../kernel/src/fs/breenfs/txn.rs"]
pub mod txn;

pub mod corrupt;
pub mod crash;
pub mod minimize;
pub mod model;
#[path = "../../../kernel/src/fs/breenfs/ops.rs"]
pub mod ops;
#[path = "../../../kernel/src/fs/breenfs/ordered.rs"]
pub mod ordered;
pub mod recording;
// Declared here, not in recording.rs, which vfs-host-tests also compiles.
#[cfg(test)]
mod recording_tests;
pub mod stream;
pub mod staging_stream;

#[path = "../../../kernel/src/block/read_failure.rs"]
pub mod read_failure;

#[path = "../../../kernel/src/block/claims.rs"]
pub mod claims;

#[path = "../../../kernel/src/block/stacked.rs"]
pub mod stacked;

#[path = "../../../kernel/src/block/write_policy.rs"]
pub mod write_policy;

#[cfg(test)]
#[path = "../../../kernel/src/block/held.rs"]
mod held;

/// Host fixture for the synchronous kernel block-device surface.
pub mod block {
    #[cfg(test)]
    pub(crate) use crate::held;
    pub use crate::{claims, read_failure, stacked, write_policy::HardwareDisk};
    use read_failure::VirtioReadFailure;
    pub use crate::buffer_cache as cache;
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum BlockError {
        IoError,
        KillClaimed,
        VirtioRead(VirtioReadFailure),
        AhciRead(read_failure::AhciReadError),
        OutOfMemory,
        OutOfBounds,
        Unsupported,
    }

    /// Mirrors kernel/src/block/mod.rs `WriteTicket`.
    #[must_use]
    #[derive(Debug)]
    pub struct WriteTicket {
        pub slot: usize,
        pub token: u64,
        pub record: usize,
        pub bytes: usize,
    }
    pub trait BlockDevice: Send + Sync {
        fn cache_units(&self) -> usize { 1 }
        /// As the kernel trait: a device is writable unless it says otherwise.
        fn is_read_only(&self) -> bool {
            false
        }
        /// As the kernel trait: whether its sectors are another filesystem's file.
        fn stacked(&self) -> bool {
            false
        }
        fn hardware_disk(&self) -> Option<HardwareDisk> { None }
        fn identity(&self) -> usize {
            self as *const Self as *const () as usize
        }
        fn extent(&self) -> claims::Extent {
            claims::Extent { disk: self.identity(), first: 0, sectors: self.num_blocks() }
        }
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError>;
        fn read_block_for_update(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            self.read_block(block, buf)
        }
        fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
            let size = self.block_size();
            if buf.len() < count.saturating_mul(size) {
                return Err(BlockError::IoError);
            }
            for i in 0..count {
                self.read_block(start + i as u64, &mut buf[i * size..(i + 1) * size])?;
            }
            Ok(())
        }
        fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError>;
        /// Mirrors kernel/src/block/mod.rs: one write_block per block by default.
        fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
            let size = self.block_size();
            if buf.len() < count.checked_mul(size).ok_or(BlockError::IoError)? {
                return Err(BlockError::IoError);
            }
            for i in 0..count {
                self.write_block(start + i as u64, &buf[i * size..(i + 1) * size])?;
            }
            Ok(())
        }
        fn max_single_write_bytes(&self) -> usize { 0 }
        fn max_write_window_bytes(&self) -> usize { 0 }
        fn block_size(&self) -> usize;
        fn num_blocks(&self) -> u64;
        fn flush(&self) -> Result<(), BlockError>;
        /// Mirrors kernel/src/block/mod.rs: the default writes synchronously.
        fn start_write(&self, start_block: u64, buf: &[u8]) -> Result<Option<WriteTicket>, BlockError> {
            let size = self.block_size();
            if size == 0 || buf.len() % size != 0 { return Err(BlockError::IoError); }
            self.write_blocks(start_block, buf.len() / size, buf).map(|()| None)
        }
        fn finish_write(&self, ticket: WriteTicket) -> Result<(), BlockError> {
            let _ = ticket;
            Err(BlockError::IoError)
        }

        /// Largest write `start_write` leaves on the device after it returns; 0
        /// when it writes synchronously (the default), so a caller keeps its own
        /// windowed writes instead of splitting them into started chains.
        fn max_started_write_bytes(&self) -> usize { 0 }
        fn discard(&self, start: u64, count: u64) -> Result<(), BlockError> {
            let _ = (start, count);
            Err(BlockError::Unsupported)
        }
    }
}

pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}

#[path = "../../../kernel/src/block/cache.rs"]
pub mod buffer_cache;

use alloc::{collections::BTreeMap, vec::Vec};

pub type Ino = u64;
pub const ROOT: Ino = 2;
pub const MAX_FILE_SIZE: u64 = (1u64 << 63) - 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Errno {
    EPERM,
    ENOENT,
    ENODATA,
    EEXIST,
    ENOTDIR,
    EISDIR,
    EINVAL,
    EFBIG,
    EMLINK,
    ENAMETOOLONG,
    ENOTEMPTY,
    EIO,
    ENOMEM,
    EROFS,
    EBUSY,
    ENOSPC,
}

/// Adapter absence is separate from a filesystem's POSIX error response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Errno(Errno),
    Unimplemented,
}
pub type Result<T> = core::result::Result<T, Error>;
impl From<Errno> for Error {
    fn from(value: Errno) -> Self {
        Self::Errno(value)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Time {
    pub seconds: i64,
    pub nanos: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Metadata {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    pub atime: Time,
    pub mtime: Time,
    pub ctime: Time,
    pub btime: Time,
}

/// Sparse representation omits bytes whose value is 0, including holes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Contents {
    File {
        size: u64,
        bytes: BTreeMap<u64, u8>,
    },
    Directory {
        parent: Ino,
        entries: BTreeMap<Vec<u8>, Ino>,
    },
    Symlink(Vec<u8>),
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Inode {
    pub metadata: Metadata,
    pub contents: Contents,
    pub xattrs: BTreeMap<Vec<u8>, Vec<u8>>,
}
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct State {
    pub inodes: BTreeMap<Ino, Inode>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SetAttr {
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub atime: Option<Time>,
    pub mtime: Option<Time>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    Create {
        dir: Ino,
        name: Vec<u8>,
        mode: u32,
    },
    Write {
        ino: Ino,
        offset: u64,
        bytes: Vec<u8>,
    },
    Truncate {
        ino: Ino,
        size: u64,
    },
    Link {
        ino: Ino,
        dir: Ino,
        name: Vec<u8>,
    },
    Unlink {
        dir: Ino,
        name: Vec<u8>,
    },
    Rename {
        from_dir: Ino,
        from: Vec<u8>,
        to_dir: Ino,
        to: Vec<u8>,
    },
    Mkdir {
        dir: Ino,
        name: Vec<u8>,
        mode: u32,
    },
    Rmdir {
        dir: Ino,
        name: Vec<u8>,
    },
    Symlink {
        dir: Ino,
        name: Vec<u8>,
        target: Vec<u8>,
    },
    Setattr {
        ino: Ino,
        attrs: SetAttr,
    },
    Setxattr {
        ino: Ino,
        name: Vec<u8>,
        value: Vec<u8>,
    },
    Removexattr {
        ino: Ino,
        name: Vec<u8>,
    },
    Fsync {
        ino: Ino,
    },
    Remount,
    Snapshot {
        name: Vec<u8>,
        read_only: bool,
    },
    Clone {
        name: Vec<u8>,
    },
    DeleteSnapshot {
        name: Vec<u8>,
    },
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Operation {
    pub at: Time,
    pub action: Action,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reply {
    Done,
    Inode(Ino),
    Written(usize),
}

/// Logical root contents and the snapshot's write policy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RootState {
    pub read_only: bool,
    pub state: State,
}
pub type Roots = BTreeMap<Vec<u8>, RootState>;

/// Paths, credentials, umask and symlink traversal belong to the VFS (design 1.1).
/// Adapters use the supplied logical clock and expose logical bytes and metadata.
pub trait Fs {
    fn execute(&mut self, op: &Operation) -> Result<Reply>;
    fn state(&self) -> Result<State>;
    fn roots(&self) -> Result<Roots> {
        Ok(BTreeMap::from([(
            b"default".to_vec(),
            RootState {
                read_only: false,
                state: self.state()?,
            },
        )]))
    }
    fn select_root(&mut self, _name: &[u8]) -> Result<()> {
        Err(Error::Unimplemented)
    }
}

pub mod writer;
pub use writer::WriterAdapter;
#[cfg(test)]
mod test_image;

#[cfg(test)]
#[path = "../../../kernel/src/memory/checkpoint.rs"]
mod checkpoint;
#[cfg(test)]
#[path = "../../../kernel/src/memory/heap_index.rs"]
#[allow(dead_code)]
mod heap_index;
#[cfg(test)]
mod vfs_support;
#[cfg(test)]
pub use vfs_support::{
    attrs, capability, credentials, errno, fs, memory, namespaces, permissions, process, syscall, syscall_errno, task,
    test_control, time, vfs,
};
#[cfg(test)]
#[path = "../../../kernel/src/fs/breenfs/commit_signal.rs"]
mod commit_signal;
#[cfg(test)]
#[path = "../../../kernel/src/fs/breenfs/dirty.rs"]
pub mod dirty;
#[cfg(test)]
#[path = "../../../kernel/src/fs/breenfs/mount_lock.rs"]
mod mount_lock;
/// The kernel's lock types (E2.6a), compiled unchanged: `MountLock` is a
/// `sync::SleepLock`.
#[cfg(test)]
#[path = "../../../kernel/src/sync/line.rs"]
pub mod line;
#[path = "../../../kernel/src/sync/tally.rs"]
pub mod tally;
#[cfg(test)]
#[path = "../../../kernel/src/sync/lock_core.rs"]
pub mod lock_core;
#[cfg(test)]
#[path = "../../../kernel/src/sync/validator.rs"]
pub mod validator;
#[cfg(test)]
#[path = "../../../kernel/src/sync/sleep_lock.rs"]
pub mod sleep_lock;
/// journal_apply's overlay takes `SpinLock` in test and non-test builds of this crate.
pub mod sync {
    #[cfg(test)]
    pub use crate::line;
    pub use crate::tally;
    #[cfg(test)]
    pub use crate::sleep_lock::{Progress, SleepGuard, SleepLock, SleepReadGuard, SleepRwLock, SleepWriteGuard};
    pub type SpinLock<T> = spin::Mutex<T>;
    pub type SpinLockGuard<'a, T> = spin::MutexGuard<'a, T>;
}
pub mod irq_safe_mutex {
    // Host tests run on OS threads and have no guest interrupts to mask.
    pub type IrqSafeMutex<T> = spin::Mutex<T>;
}
#[cfg(test)]
#[path = "../../../kernel/src/fs/breenfs/vfs.rs"]
pub mod vfs_adapter;
#[cfg(test)]
#[path = "../../../kernel/src/fs/breenfs/mount_args.rs"]
pub mod mount_args;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Difference {
    pub root: Vec<u8>,
    pub expected_read_only: Option<bool>,
    pub actual_read_only: Option<bool>,
    pub ino: Ino,
    pub expected: Option<Inode>,
    pub actual: Option<Inode>,
}

/// Diff root presence/flags and each live root's names, bytes and metadata.
pub fn compare(model: &impl Fs, fs: &impl Fs) -> Result<Vec<Difference>> {
    let expected = model.roots()?;
    let actual = fs.roots()?;
    let mut names: Vec<_> = expected.keys().chain(actual.keys()).cloned().collect();
    names.sort_unstable();
    names.dedup();
    let mut differences = Vec::new();
    for name in names {
        let a = expected.get(&name);
        let b = actual.get(&name);
        let expected_read_only = a.map(|root| root.read_only);
        let actual_read_only = b.map(|root| root.read_only);
        let empty = State::default();
        let a = a.map(|root| &root.state).unwrap_or(&empty);
        let b = b.map(|root| &root.state).unwrap_or(&empty);
        let mut ids: Vec<_> = a.inodes.keys().chain(b.inodes.keys()).copied().collect();
        ids.sort_unstable();
        ids.dedup();
        for ino in ids {
            let a = a.inodes.get(&ino);
            let b = b.inodes.get(&ino);
            if a != b || (ino == ROOT && expected_read_only != actual_read_only) {
                differences.push(Difference {
                    root: name.clone(),
                    expected_read_only,
                    actual_read_only,
                    ino,
                    expected: a.cloned(),
                    actual: b.cloned(),
                });
            }
        }
    }
    Ok(differences)
}

#[path = "../../../kernel/src/fs/breenfs/preempt.rs"]
pub mod preempt;
