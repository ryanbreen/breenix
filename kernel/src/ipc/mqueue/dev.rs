//! /dev/mqueue: the queue names as a directory, as Linux's mqueue
//! filesystem shows them. The names are those of the caller's IPC namespace,
//! where Linux's mount keeps those of the process that mounted it. Listing it
//! lists the queues, opening a name opens
//! (or with O_CREAT creates) that queue as mq_open would, without forcing
//! close-on-exec, reading the descriptor gives the queue's status text, and
//! unlinking a name is mq_unlink.

use super::store;
use super::MqFile;
use crate::fs::devfs::entries::MQUEUE_DIRECTORY_INO;
use crate::fs::notify::Acted;
use crate::fs::permissions::Credentials;
use crate::fs::vfs::mount_table::MountHold;
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::object::{DirentBatch, IpcFile};
use crate::syscall::errno::{EACCES, EINVAL, EISDIR, ENOENT, ENOMEM, ENOTDIR, ESRCH};
use crate::syscall::fs::{Stat, O_DIRECTORY, O_TRUNC};
use crate::syscall::SyscallResult;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

/// The directory's mode: sticky and writable by all, as Linux mounts it.
const DIRECTORY_MODE: u32 = 0o041777;
const O_CREAT: u32 = 0o100;
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;

/// What `path` names under /dev/mqueue: the directory (an empty name), a
/// queue name, or nothing (a deeper path); `None` for a path outside it.
enum Entry<'a> {
    Directory,
    Name(&'a [u8]),
    Nothing,
}

fn entry(path: &str) -> Option<Entry<'_>> {
    if path == "/dev/mqueue" || path == "/dev/mqueue/" {
        return Some(Entry::Directory);
    }
    let name = path.strip_prefix("/dev/mqueue/")?;
    Some(if name.contains('/') { Entry::Nothing } else { Entry::Name(name.as_bytes()) })
}

fn result(r: Result<u64, u64>) -> SyscallResult {
    match r {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn device() -> u64 {
    crate::fs::vfs::mount::find_mount("/dev")
        .and_then(crate::fs::vfs::mount::device_id)
        .unwrap_or(0)
}

fn fill_directory(st: &mut Stat) {
    st.st_dev = device();
    st.st_ino = MQUEUE_DIRECTORY_INO;
    st.st_mode = DIRECTORY_MODE;
    st.st_nlink = 2;
    st.st_blksize = 4096;
}

/// The queue `name` names, if any.
fn lookup(name: &[u8]) -> Option<Arc<super::MessageQueue>> {
    crate::ipc::namespace::current().queues().lock().get(name).cloned()
}

pub fn virtual_entry(path: &str) -> Option<Option<bool>> {
    Some(match entry(path)? {
        Entry::Directory => Some(true),
        Entry::Name(name) => lookup(name).map(|_| false),
        Entry::Nothing => None,
    })
}

/// open(2) of the directory, entered through the mount `through`, or of a queue
/// name.
pub fn open_path(
    path: &str, flags: u32, mode: u32, through: Option<&MountHold>, opened: &mut Acted,
) -> Option<SyscallResult> {
    Some(result(match entry(path)? {
        Entry::Directory => open_directory(flags, through, opened),
        Entry::Name(_) if flags & O_DIRECTORY != 0 => Err(ENOTDIR as u64),
        Entry::Name(name) => store::check_name(name)
            .and_then(|()| super::calls::open_descriptor(name, flags, mode, None, flags, opened)),
        Entry::Nothing => Err(ENOENT as u64),
    }))
}

fn open_directory(flags: u32, through: Option<&MountHold>, opened: &mut Acted) -> Result<u64, u64> {
    if flags & 3 != 0 || flags & (O_CREAT | O_TRUNC) != 0 {
        return Err(EISDIR as u64);
    }
    let file: Arc<dyn IpcFile> =
        Arc::try_new(MqDirectory { position: AtomicU64::new(0) }).map_err(|_| ENOMEM as u64)?;
    let descriptor = FileDescriptor::try_opened(FdKind::Ipc(file), flags)?.on_mount(through.map(MountHold::again));
    opened.on(&descriptor);
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    crate::process::with_process_manager(|manager| {
        let (_, process) = manager.find_process_by_thread_mut(tid).ok_or(ESRCH as u64)?;
        let slot = process.fd_table.try_reserve_slot().map_err(|e| e as u64)?;
        process.fd_table.install_held(slot, descriptor).map(|fd| fd as u64).map_err(|_| ESRCH as u64)
    })
    .ok_or(ESRCH as u64)?
}

/// unlink(2) of a queue name is mq_unlink.
pub fn unlink_path(path: &str) -> Option<SyscallResult> {
    Some(result(match entry(path)? {
        Entry::Directory => Err(EISDIR as u64),
        Entry::Name(name) => {
            store::check_name(name)
                .and_then(|()| Credentials::current(false))
                .and_then(|cred| super::unlink(name, &cred).map(|()| 0))
        }
        Entry::Nothing => Err(ENOENT as u64),
    }))
}

pub(crate) fn fill_queue_stat(file: &MqFile, st: &mut Stat) {
    file.fill_stat(st);
    st.st_dev = device();
}

/// Fill `st` for the directory, or for a queue, which is returned.
pub fn stat_path(path: &str, st: &mut Stat) -> Option<Result<Option<MqFile>, u64>> {
    Some(match entry(path)? {
        Entry::Directory => {
            fill_directory(st);
            Ok(None)
        }
        Entry::Name(name) => lookup(name).ok_or(ENOENT as u64).map(|queue| {
            let file = MqFile::new(queue);
            fill_queue_stat(&file, st);
            Some(file)
        }),
        Entry::Nothing => Err(ENOENT as u64),
    })
}

/// access(2): the directory's mode, or the queue's owner and mode.
pub fn access_path(path: &str, mode: u32, cred: &Credentials) -> Option<SyscallResult> {
    let (uid, gid, bits) = match entry(path)? {
        Entry::Directory => (crate::fs::attrs::Kuid::ROOT, crate::fs::attrs::Kgid::ROOT, DIRECTORY_MODE),
        Entry::Name(name) => match lookup(name) {
            Some(queue) => {
                let inner = queue.inner.lock();
                (inner.uid, inner.gid, inner.mode)
            }
            None => return Some(SyscallResult::Err(ENOENT as u64)),
        },
        Entry::Nothing => return Some(SyscallResult::Err(ENOENT as u64)),
    };
    Some(if cred.may(crate::fs::attrs::InodeAttrs::of(bits, uid, gid), mode) { SyscallResult::Ok(0) } else { SyscallResult::Err(EACCES as u64) })
}

/// An open /dev/mqueue directory and its position. Entry positions are
/// stable across creates and unlinks: `.` is 0, `..` is 1 and a queue is its
/// inode number plus 2, and the listing runs in that order.
struct MqDirectory {
    position: AtomicU64,
}

impl core::fmt::Debug for MqDirectory {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("MqDirectory")
    }
}

/// What fstat reports as /dev's inode number, for `..`.
const DEV_DIRECTORY_INO: u64 = 1;

impl MqDirectory {
    /// The records from position `from` that fit in `count` bytes and in one
    /// stack batch, the position after the last, and whether an entry was
    /// left out. Built under the names' lock, with no user memory touched and no
    /// allocation. A record's d_off is the position after it.
    fn batch(from: u64, count: usize) -> (DirentBatch, u64, bool) {
        let mut out = DirentBatch::new();
        let mut at = from;
        for (position, ino, name) in [(0, MQUEUE_DIRECTORY_INO, &b"."[..]), (1, DEV_DIRECTORY_INO, &b".."[..])] {
            if at == position {
                if !out.push(count, ino, position + 1, DT_DIR, name) {
                    return (out, at, true);
                }
                at = position + 1;
            }
        }
        let ipc = crate::ipc::namespace::current();
        let names = ipc.queues().lock();
        loop {
            let next = names.iter().filter(|(_, q)| q.ino() + 2 >= at).min_by_key(|(_, q)| q.ino());
            let Some((name, queue)) = next else {
                return (out, at, false);
            };
            let position = queue.ino() + 2;
            if !out.push(count, queue.ino(), position + 1, DT_REG, name) {
                return (out, at, true);
            }
            at = position + 1;
        }
    }
}

impl IpcFile for MqDirectory {
    fn virtual_directory(&self) -> Option<&str> {
        Some("/dev/mqueue")
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut Stat) {
        fill_directory(st);
    }

    fn statfs_magic(&self) -> u64 {
        0x19800202
    }

    /// The records are built and copied out, then the position is advanced
    /// from where they began; a concurrent read of the same description that
    /// moved it first makes this one start again from there. A buffer too
    /// small for the next record is EINVAL.
    fn getdents(&self, dirp: u64, count: usize) -> Result<u64, u64> {
        loop {
            let from = self.position.load(Ordering::Acquire);
            let (batch, next, more) = Self::batch(from, count);
            let records = batch.as_bytes();
            if records.is_empty() {
                return if more { Err(EINVAL as u64) } else { Ok(0) };
            }
            crate::syscall::userptr::write_user_bytes(dirp, records.as_ptr(), records.len())?;
            if self.position.compare_exchange(from, next, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return Ok(records.len() as u64);
            }
        }
    }
}
