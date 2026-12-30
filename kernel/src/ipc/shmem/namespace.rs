//! /dev/shm hooks and descriptor methods shared by both syscall dispatchers.
use super::ShmObject;
use crate::fs::notify::{self, rules::{IN_CLOSE_NOWRITE, IN_CLOSE_WRITE}, Acted};
use crate::fs::vfs::held_names::{self, HeldName};
use crate::fs::vfs::mount_table::MountHold;
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::object::{Deliver, DirentBatch, Gather, IpcFile, Scatter, WriteAt};
use crate::ipc::sleep_mutex::SleepMutex;
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::sync::{SleepGuard, SleepLock};
use crate::memory::vma::{MmapFlags, Protection};
use crate::syscall::{errno, fs::Stat, SyscallResult};
use alloc::{string::String, sync::Arc, vec::Vec};
use core::{ops::Range, sync::atomic::{AtomicU32, Ordering}};

struct NameEntry {
    name: String,
    object: Arc<ShmObject>,
    cookie: u64,
}
static NEXT_COOKIE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(3);
/// The names, in the order of their cookies. The lock sleeps, since nothing caps
/// the names and finding one walks them; only system calls take it.
fn shm_names() -> SleepGuard<'static, Vec<NameEntry>> {
    static NAMES: spin::Once<SleepLock<Vec<NameEntry>>> = spin::Once::new();
    NAMES.call_once(|| SleepLock::new(Vec::new())).lock()
}
const O_CREAT: u32 = 0x40;
const O_EXCL: u32 = 0x80;
const O_TRUNC: u32 = 0x200;

fn component(path: &str) -> Option<Result<&str, u64>> {
    if path == "/dev/shm" || path == "/dev/shm/" {
        return Some(Ok(""));
    }
    let name = path.strip_prefix("/dev/shm/")?;
    Some(if name.len() > 255 {
        Err(errno::ENAMETOOLONG as u64)
    } else if name.contains('/') || name == "." || name == ".." {
        Err(errno::EINVAL as u64)
    } else {
        Ok(name)
    })
}
/// The mount and the folder that a name of /dev/shm has in `held_names`, where a
/// path is the name alone.
const NAMES: usize = usize::MAX;
const FOLDER: u64 = 0x1000;

fn held_name(object: &ShmObject, name: &str) -> Result<Arc<HeldName>, u64> {
    HeldName::new(NAMES, object.ino(), name.as_bytes(), FOLDER).map_err(u64::from)
}
fn device() -> u64 {
    crate::fs::vfs::mount::find_mount("/dev")
        .and_then(crate::fs::vfs::mount::device_id)
        .unwrap_or(0)
}
fn fill_directory(st: &mut Stat) {
    st.st_dev = device();
    st.st_ino = FOLDER;
    st.st_mode = 0o040000 | 0o1777;
    st.st_nlink = 2;
    st.st_blksize = 4096;
}
struct ShmDirectory {
    cookie: IrqSafeMutex<u64>,
}
impl core::fmt::Debug for ShmDirectory {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("ShmDirectory")
    }
}
impl IpcFile for ShmDirectory {
    fn virtual_directory(&self) -> Option<&str> {
        Some("/dev/shm")
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn fill_stat(&self, st: &mut Stat) {
        fill_directory(st);
    }
    fn seek(&self, offset: i64, whence: i32) -> Result<u64, u64> {
        let old = reserve_position(&self.cookie);
        let result = seek_position(old, 0, offset, whence, true);
        *self.cookie.lock() = result.as_ref().copied().unwrap_or(old);
        result
    }
    fn read(&self, _buf: u64, _count: usize) -> Result<u64, u64> {
        Err(errno::EISDIR as u64)
    }
    fn write(&self, _bytes: &[u8], _append: bool) -> Result<u64, u64> {
        Err(errno::EISDIR as u64)
    }
    fn getdents(&self, dirp: u64, count: usize) -> Result<u64, u64> {
        // Reserve the description's cookie without holding an IRQ-safe lock
        // during user access. A concurrent reader retries instead of copying
        // the same batch. u64::MAX is outside the inode cookie domain.
        let offset = loop {
            let mut cookie = self.cookie.lock();
            if *cookie != u64::MAX {
                let offset = *cookie;
                *cookie = u64::MAX;
                break offset;
            }
            drop(cookie);
            crate::task::scheduler::yield_current();
        };
        let batch = directory_entries(offset, count);
        let result = batch.and_then(|batch| {
            let bytes = batch.as_bytes();
            crate::syscall::userptr::write_user_bytes(dirp, bytes.as_ptr(), bytes.len())
                .map_err(|_| errno::EFAULT as u64)?;
            let next = if bytes.is_empty() {
                offset
            } else {
                let mut at = 0;
                let mut next = offset;
                while at < bytes.len() {
                    next = u64::from_ne_bytes(bytes[at + 8..at + 16].try_into().unwrap());
                    at += u16::from_ne_bytes(bytes[at + 16..at + 18].try_into().unwrap()) as usize;
                }
                next
            };
            Ok((bytes.len() as u64, next))
        });
        *self.cookie.lock() = result.as_ref().map_or(offset, |(_, next)| *next);
        result.map(|(len, _)| len)
    }
}
pub struct ShmFile {
    object: Arc<ShmObject>,
    writable: bool,
    linkable: bool,
    /// Entered for the whole of a call that reads or writes there, or moves it.
    position: SleepMutex<u64>,
    /// memfd_create(2)'s name for it, which only /proc shows.
    memfd: Option<Arc<Vec<u8>>>,
    /// The name of /dev/shm that it was opened by, as renames change it.
    name: Option<Arc<HeldName>>,
    /// What inotify(7) calls its last close: 0 for one that no open(2) made.
    closes: AtomicU32,
    /// Held by an open that writes a memfd, except by the one that made it:
    /// that program can be run while its maker still has it open.
    _writer: Option<super::object::Writer>,
}
/// A memfd that a process runs (`Running`), with its name.
#[derive(Debug)]
pub(crate) struct RunningMemfd {
    running: super::Running,
    name: Arc<Vec<u8>>,
}
impl RunningMemfd {
    pub(crate) fn object(&self) -> &Arc<ShmObject> {
        self.running.object()
    }
    pub(crate) fn name(&self) -> &[u8] {
        &self.name
    }
    /// A read-only open of it.
    pub(crate) fn opened(&self) -> Result<FileDescriptor, u64> {
        let mut file = ShmFile::on(self.object().clone(), false);
        file.memfd = Some(self.name.clone());
        let file = Arc::try_new(file).map_err(|_| errno::ENOMEM as u64)?;
        let descriptor = FileDescriptor::try_opened(FdKind::Ipc(file.clone()), 0)?;
        file.was_opened();
        Ok(descriptor)
    }
}
impl core::fmt::Debug for ShmFile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ShmFile")
            .field("object", &self.object)
            .finish()
    }
}
/// The last descriptor of the open file closed.
impl Drop for ShmFile {
    fn drop(&mut self) {
        let closes = *self.closes.get_mut();
        if notify::wanted(closes) {
            notify::shared(self, closes);
        }
    }
}
impl ShmFile {
    fn on(object: Arc<ShmObject>, writable: bool) -> Self {
        let position = SleepMutex::new(0);
        Self { object, writable, linkable: false, position, memfd: None, name: None, closes: AtomicU32::new(0), _writer: None }
    }
    /// open(2) made it, so its last close is told, and so are its reads and writes.
    fn was_opened(&self) {
        self.closes.store(if self.writable { IN_CLOSE_WRITE } else { IN_CLOSE_NOWRITE }, Ordering::Release);
    }
    /// Whether inotify(7) is told of what goes through it: not through the descriptor
    /// that memfd_create(2) gave, as on Linux.
    pub(crate) fn tells(&self) -> bool {
        self.closes.load(Ordering::Acquire) != 0
    }
    pub(crate) fn name(&self) -> Option<&HeldName> {
        self.name.as_deref()
    }
    /// A memory object of the caller's under no name in /dev/shm, open for
    /// reading and writing, with the mode and the seals it begins with.
    pub(crate) fn memfd(name: Vec<u8>, mode: u32, seals: u32) -> Result<Self, u64> {
        let cred = crate::fs::permissions::Credentials::current(false)?;
        let object = ShmObject::new(0, mode, cred.euid, cred.egid)?;
        object.unlink();
        object.start_seals(seals);
        let mut file = Self::on(object, true);
        file.memfd = Some(Arc::try_new(name).map_err(|_| errno::ENOMEM as u64)?);
        Ok(file)
    }
    pub(crate) fn object(&self) -> &Arc<ShmObject> {
        &self.object
    }
    pub(crate) fn position(&self) -> &SleepMutex<u64> {
        &self.position
    }
    /// Write `bytes` at the entered position, which moves. sendfile(2) is several
    /// writes, on Linux too: when a limit cuts one short, the next begins at the
    /// limit, and is refused, with SIGXFSZ for RLIMIT_FSIZE.
    pub(crate) fn write_entered(&self, position: &mut u64, bytes: &[u8]) -> Result<u64, u64> {
        let mut done = 0;
        while done < bytes.len() {
            match self.write_at(*position, &bytes[done..]) {
                Ok(written) => {
                    *position += written;
                    done += written as usize;
                }
                Err(errno) if done == 0 => return Err(errno),
                Err(_) => break,
            }
        }
        Ok(done as u64)
    }
    /// How many of `count` bytes one write puts at `start`, once for the whole write:
    /// up to RLIMIT_FSIZE, with SIGXFSZ when nothing fits, and what the seals leave.
    fn room(&self, start: u64, count: usize) -> Result<usize, u64> {
        use super::seal;
        use crate::syscall::resource;
        if count == 0 {
            return Ok(0);
        }
        // What the largest file has no place for is EINVAL on Linux.
        start.checked_add(count as u64).filter(|end| *end <= i64::MAX as u64).ok_or(errno::EINVAL as u64)?;
        let fits = resource::write_length(start, count, resource::current_fsize())
            .inspect_err(|_| resource::signal_fsize())?;
        let seals = self.object.seals();
        if seals & (seal::WRITE | seal::FUTURE_WRITE) != 0 {
            return Err(errno::EPERM as u64);
        }
        let size = self.object.size();
        if seals & seal::GROW == 0 || start + fits as u64 <= size {
            return Ok(fits);
        }
        // fcntl(2), F_SEAL_GROW: the pages before the one that would make the file
        // longer are written.
        match (size - size % super::PAGE_SIZE).saturating_sub(start) {
            0 => Err(errno::EPERM as u64),
            within => Ok(within as usize),
        }
    }
    /// One write of `count` bytes by `piece`, which gets a part of them and where
    /// it goes, and says how many it wrote there.
    fn write_by(
        &self, count: usize, most: usize, at: WriteAt, mut piece: impl FnMut(Range<usize>, u64) -> Result<u64, u64>,
    ) -> Result<u64, u64> {
        if count == 0 {
            return Ok(0);
        }
        let mut position = match at {
            WriteAt::Position | WriteAt::End => Some(self.position.enter()?),
            WriteAt::Append | WriteAt::Offset(_) => None,
        };
        let _io = self.object.io_guard();
        let start = match (at, &position) {
            (WriteAt::Offset(offset), _) => offset,
            (WriteAt::Position, Some(position)) => **position,
            _ => self.object.size(),
        };
        let written = whole(self.room(start, count)?, most, |part| { let to = start + part.start as u64; piece(part, to) })?;
        if let Some(position) = &mut position {
            **position = start + written;
        }
        Ok(written)
    }
    /// The memfd as a program to run, until the result is dropped; None for a
    /// file of /dev/shm.
    pub(crate) fn run(&self) -> Option<Result<RunningMemfd, u64>> {
        let name = self.memfd.clone()?;
        Some(super::Running::new(&self.object).map(|running| RunningMemfd { running, name }))
    }
    /// open(2) of the file through its link in /proc/PID/fd: another open of
    /// the same file, with its own position and access, which the file's owner
    /// and mode decide.
    pub(crate) fn reopened(&self, flags: u32, cred: &crate::fs::permissions::Credentials) -> Result<FileDescriptor, u64> {
        let wanted = match flags & 3 {
            0 => 4,
            1 => 2,
            _ => 6,
        } | if flags & O_TRUNC != 0 { 2 } else { 0 };
        let (mode, uid, gid, _) = self.object.metadata();
        if !cred.may(crate::fs::attrs::InodeAttrs::of(mode, uid, gid), wanted) {
            return Err(errno::EACCES as u64);
        }
        if flags & crate::syscall::fs::O_NOATIME != 0 && !cred.owns(crate::fs::attrs::InodeAttrs::of(mode, uid, gid)) {
            return Err(errno::EPERM as u64);
        }
        let writer = (wanted & 2 != 0).then(|| super::object::Writer::new(&self.object)).transpose()?;
        let mut file = Self::on(self.object.clone(), flags & 3 != 0);
        (file.memfd, file.name, file._writer) = (self.memfd.clone(), self.name.clone(), writer);
        let file = Arc::try_new(file).map_err(|_| errno::ENOMEM as u64)?;
        let descriptor = FileDescriptor::try_opened(FdKind::Ipc(file.clone()), flags)?;
        if flags & O_TRUNC != 0 {
            file.cut(0)?;
        }
        file.was_opened();
        Ok(descriptor)
    }
    /// The file for an O_PATH descriptor, which reads and writes nothing.
    pub(crate) fn handle(&self) -> Result<Arc<dyn IpcFile>, u64> {
        let mut file = Self::on(self.object.clone(), false);
        (file.linkable, file.memfd, file.name) = (self.linkable, self.memfd.clone(), self.name.clone());
        Ok(Arc::try_new(file).map_err(|_| errno::ENOMEM as u64)?)
    }
    /// truncate(2) by the file's link in /proc/PID/fd.
    pub(crate) fn truncate_by_name(&self, len: u64, cred: &crate::fs::permissions::Credentials) -> Result<(), u64> {
        let (mode, uid, gid, _) = self.object.metadata();
        if !cred.may(crate::fs::attrs::InodeAttrs::of(mode, uid, gid), 2) {
            return Err(errno::EACCES as u64);
        }
        let _writer = super::object::Writer::new(&self.object)?;
        self.cut(len)
    }
    /// fcntl(2), F_ADD_SEALS.
    pub(crate) fn add_seals(&self, seals: u32) -> Result<(), u64> {
        self.object.add_seals(seals)
    }
    fn cut(&self, len: u64) -> Result<(), u64> {
        use super::seal;
        let _io = self.object.io_guard();
        let size = self.object.size();
        if len > size && len > crate::syscall::resource::current_fsize() {
            crate::syscall::resource::signal_fsize();
            return Err(errno::EFBIG as u64);
        }
        let seals = self.object.seals();
        if len < size && seals & seal::SHRINK != 0 || len > size && seals & seal::GROW != 0 {
            return Err(errno::EPERM as u64);
        }
        self.object.resize_locked(len)
    }
    /// Up to `count` bytes from `at`.
    fn copied(&self, at: u64, count: usize) -> Result<Vec<u8>, u64> {
        let _io = self.object.io_guard();
        let len = (count as u64)
            .min(self.object.size().saturating_sub(at))
            .min(PIECE as u64) as usize;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| errno::ENOMEM as u64)?;
        bytes.resize(len, 0);
        self.object.read_locked(at, &mut bytes);
        Ok(bytes)
    }
    /// Write `bytes`, for which there is `room`, at `start` with the I/O guard held:
    /// how many went.
    fn put_locked(&self, start: u64, bytes: &[u8]) -> Result<u64, u64> {
        if !bytes.is_empty() {
            self.object.was_modified();
        }
        let mut done = 0;
        while done < bytes.len() {
            let offset = start + done as u64;
            let part = (bytes.len() - done)
                .min((super::PAGE_SIZE - offset % super::PAGE_SIZE) as usize);
            // A page that cannot be backed is no room for the data:
            // write(2) gives ENOSPC there and lists no ENOMEM.
            if let Err(e) = self.object.write_page_locked(offset, &bytes[done..done + part]) {
                let e = if e == errno::ENOMEM as u64 { errno::ENOSPC as u64 } else { e };
                return if done == 0 { Err(e) } else { Ok(done as u64) };
            }
            done += part;
        }
        Ok(done as u64)
    }
    pub(crate) fn memfd_name(&self) -> Option<&[u8]> {
        self.memfd.as_ref().map(|name| name.as_slice())
    }
}
impl IpcFile for ShmFile {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn fill_stat(&self, st: &mut Stat) {
        st.st_dev = device();
        st.st_ino = self.object.ino();
        let (mode, uid, gid, _) = self.object.metadata();
        st.st_mode = 0o100000 | mode;
        st.st_nlink = self.object.links().into();
        st.st_uid = uid;
        st.st_gid = gid;
        st.st_size = self.object.size() as i64;
        st.st_blksize = 4096;
        st.st_blocks = (self.object.allocated_pages() * 8) as i64;
        let times = self.object.times();
        (st.st_atime, st.st_atime_nsec) = (times.accessed.sec, times.accessed.nsec.into());
        (st.st_mtime, st.st_mtime_nsec) = (times.modified.sec, times.modified.nsec.into());
        (st.st_ctime, st.st_ctime_nsec) = (times.changed.sec, times.changed.nsec.into());
    }
    fn change(
        &self,
        change: crate::fs::vfs::attributes::AttributeChange,
        cred: &crate::fs::permissions::Credentials,
    ) -> Result<(), u64> {
        self.object.change(change, cred)
    }
    fn seek(&self, offset: i64, whence: i32) -> Result<u64, u64> {
        let mut position = self.position.enter()?;
        *position = seek_position(*position, self.object.size(), offset, whence, false)?;
        Ok(*position)
    }
    fn read(&self, buf: u64, count: usize) -> Result<u64, u64> {
        self.read_whole(count, &mut |done, bytes| {
            let written = crate::syscall::userptr::write_user_bytes(buf + done as u64, bytes.as_ptr(), bytes.len());
            if written.is_ok() { bytes.len() } else { 0 }
        })
    }
    fn read_whole(&self, count: usize, scatter: &mut Scatter) -> Result<u64, u64> {
        let mut position = self.position.enter()?;
        let read = whole(count, PIECE, |part| {
            let bytes = self.copied(*position + part.start as u64, part.len())?;
            match scatter(part.start, &bytes) {
                0 if !bytes.is_empty() => Err(errno::EFAULT as u64),
                taken => Ok(taken as u64),
            }
        })?;
        *position += read;
        Ok(read)
    }
    fn write_whole(&self, count: usize, at: WriteAt, gather: &mut Gather) -> Result<u64, u64> {
        self.write_by(count, PIECE, at, |part, start| self.put_locked(start, &gather(part)?))
    }
    fn takes_offset(&self) -> bool {
        true
    }
    fn read_at(&self, count: usize, offset: u64, _nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        let bytes = self.copied(offset, count)?;
        deliver(&bytes)?;
        Ok(bytes.len() as u64)
    }
    fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<u64, u64> {
        let _io = self.object.io_guard();
        let fits = self.room(offset, bytes.len())?;
        self.put_locked(offset, &bytes[..fits])
    }
    fn write_buffer_size(&self, requested: usize) -> usize {
        requested.min(PIECE)
    }
    fn goes_on(&self) -> bool {
        true
    }
    fn write(&self, bytes: &[u8], append: bool) -> Result<u64, u64> {
        let at = if append { WriteAt::End } else { WriteAt::Position };
        self.write_by(bytes.len(), bytes.len(), at, |part, start| self.put_locked(start, &bytes[part]))
    }
    fn truncate(&self, len: u64) -> Result<(), u64> {
        if !self.writable {
            return Err(errno::EINVAL as u64);
        }
        self.cut(len)
    }
    fn allocate(&self, mode: u32, offset: u64, end: u64) -> Result<(), u64> {
        use crate::fs::vfs::falloc;
        match mode {
            0 | falloc::KEEP_SIZE => self.object.allocate(offset, end, mode != 0),
            falloc::ZERO_RANGE.. => Err(errno::EOPNOTSUPP as u64),
            _ => self.object.punch(offset, end),
        }
    }
}
/// The most that a call copies at once: no buffer of the kernel is as long as the
/// request.
pub(crate) const PIECE: usize = 64 * 1024;
/// `count` bytes in parts of up to `most` by `piece`, which says how many of its
/// part it did: until all are done, until it does fewer than it was to, or until it
/// fails, which is the result only when nothing was done.
pub(crate) fn whole(
    count: usize, most: usize, mut piece: impl FnMut(Range<usize>) -> Result<u64, u64>,
) -> Result<u64, u64> {
    let mut done = 0usize;
    loop {
        let part = done..count.min(done.saturating_add(most));
        let asked = part.len();
        let got = match piece(part) {
            Ok(bytes) => bytes as usize,
            Err(errno) if done == 0 => return Err(errno),
            Err(_) => break,
        };
        done += got;
        if got < asked || done >= count || crate::syscall::fatal_signal_pending() {
            break;
        }
    }
    Ok(done as u64)
}
struct Slot {
    tid: u64,
    fd: i32,
    installed: bool,
}
impl Slot {
    fn reserve() -> Result<Self, u64> {
        let tid = super::memory_common::get_current_thread_id().ok_or(errno::ESRCH as u64)?;
        let mut guard = crate::process::manager();
        let (_, process) = guard
            .as_mut()
            .and_then(|m| m.find_process_by_thread_mut(tid))
            .ok_or(errno::ESRCH as u64)?;
        let fd = process
            .fd_table
            .try_reserve_slot()
            .map_err(|e| e as u64)?;
        Ok(Self {
            tid,
            fd,
            installed: false,
        })
    }
    fn install(mut self, descriptor: FileDescriptor, opened: &mut Acted) -> Result<u64, u64> {
        if let FdKind::Ipc(object) = &descriptor.kind {
            if let Some(file) = object.as_any().downcast_ref::<ShmFile>() {
                file.was_opened();
            }
        }
        opened.on(&descriptor);
        let mut guard = crate::process::manager();
        let (_, process) = guard
            .as_mut()
            .and_then(|m| m.find_process_by_thread_mut(self.tid))
            .ok_or(errno::ESRCH as u64)?;
        // The hold is spent whatever install_held returns: a refused install
        // gives the slot back itself (a thread exec's kill marked), so the
        // drop must not release that number again in a later hold, when a
        // CLONE_FILES sharer may have reserved it.
        self.installed = true;
        let fd = process
            .fd_table
            .install_held(self.fd, descriptor)
            .map_err(|_| errno::ESRCH as u64)?;
        Ok(fd as u64)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        if !self.installed {
            let mut guard = crate::process::manager();
            if let Some((_, process)) = guard
                .as_mut()
                .and_then(|m| m.find_process_by_thread_mut(self.tid))
            {
                process.fd_table.release_reserved(self.fd);
            }
        }
    }
}
fn result(r: Result<u64, u64>) -> SyscallResult {
    match r {
        Ok(v) => SyscallResult::Ok(v),
        Err(e) => SyscallResult::Err(e),
    }
}

/// open(2) of the directory, entered through the mount `through`, or of an
/// object's name.
pub fn open_path(
    path: &str, flags: u32, mode: u32, through: Option<&MountHold>, opened: &mut Acted,
) -> Option<SyscallResult> {
    let name = match component(path)? {
        Ok(name) => name,
        Err(e) => return Some(SyscallResult::Err(e)),
    };
    Some(result((|| {
        if flags & 3 == 3 {
            return Err(errno::EINVAL as u64);
        }
        let cred = crate::fs::permissions::Credentials::current(false)?;
        let slot = Slot::reserve()?;
        if name.is_empty() {
            if flags & 0x400000 != 0 {
                if flags & 3 != 2 {
                    return Err(errno::EINVAL as u64);
                }
                let object = ShmObject::new(0, mode & !cred.umask, cred.euid, cred.egid)?;
                object.unlink();
                let mut file = ShmFile::on(object, true);
                file.linkable = flags & O_EXCL == 0;
                let file = Arc::try_new(file).map_err(|_| errno::ENOMEM as u64)?;
                return slot.install(FileDescriptor::try_opened(FdKind::Ipc(file), flags)?, opened);
            }
            if flags & 3 != 0 || flags & (O_CREAT | O_TRUNC) != 0 {
                return Err(errno::EISDIR as u64);
            }
            let file = Arc::try_new(ShmDirectory {
                cookie: IrqSafeMutex::new(0),
            })
            .map_err(|_| errno::ENOMEM as u64)?;
            let entry = FileDescriptor::try_opened(FdKind::Ipc(file), flags)?;
            return slot.install(entry.on_mount(through.map(MountHold::again)), opened);
        }
        if flags & crate::syscall::fs::O_DIRECTORY != 0 {
            return Err(errno::ENOTDIR as u64);
        }
        let (truncate, descriptor) = {
            let mut names = shm_names();
            if let Some(entry) = names.iter().find(|e| e.name == name) {
                let object = &entry.object;
                if flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL {
                    return Err(errno::EEXIST as u64);
                }
                let wanted = match flags & 3 {
                    0 => 4,
                    1 => 2,
                    _ => 6,
                } | if flags & O_TRUNC != 0 { 2 } else { 0 };
                let (mode, uid, gid, _) = object.metadata();
                if flags & crate::syscall::fs::O_NOATIME != 0 && !cred.owns(crate::fs::attrs::InodeAttrs::of(mode, uid, gid)) {
                    return Err(errno::EPERM as u64);
                }
                if !cred.may(crate::fs::attrs::InodeAttrs::of(mode, uid, gid), wanted) {
                    return Err(errno::EACCES as u64);
                }
                let mut file = ShmFile::on(object.clone(), flags & 3 != 0);
                file.name = Some(held_name(&object, name)?);
                let file = Arc::try_new(file).map_err(|_| errno::ENOMEM as u64)?;
                let descriptor = FileDescriptor::try_opened(FdKind::Ipc(file), flags)?;
                ((flags & O_TRUNC != 0).then(|| object.clone()), descriptor)
            } else {
                if flags & O_CREAT == 0 {
                    return Err(errno::ENOENT as u64);
                }
                let mut key = String::new();
                key.try_reserve_exact(name.len())
                    .map_err(|_| errno::ENOMEM as u64)?;
                key.push_str(name);
                names.try_reserve(1).map_err(|_| errno::ENOMEM as u64)?;
                let object = ShmObject::new(0, mode & 0o7777 & !cred.umask, cred.euid, cred.egid)?;
                let mut file = ShmFile::on(object.clone(), flags & 3 != 0);
                file.name = Some(held_name(&object, name)?);
                let file = Arc::try_new(file).map_err(|_| errno::ENOMEM as u64)?;
                let descriptor = FileDescriptor::try_opened(FdKind::Ipc(file), flags)?;
                let at = names.len();
                names.insert(
                    at,
                    NameEntry {
                        name: key,
                        object: object.clone(),
                        cookie: NEXT_COOKIE.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
                    },
                );
                (None, descriptor)
            }
        };
        if let Some(object) = truncate {
            object.resize(0)?;
        }
        slot.install(descriptor, opened)
    })()))
}
pub fn unlink_path(path: &str) -> Option<SyscallResult> {
    let name = match component(path)? {
        Ok(name) => name,
        Err(e) => return Some(SyscallResult::Err(e)),
    };
    Some(result((|| {
        if name.is_empty() {
            return Err(errno::EISDIR as u64);
        }
        let cred = crate::fs::permissions::Credentials::current(false)?;
        let removed = {
            let mut names = shm_names();
            let index = names
                .iter()
                .position(|e| e.name == name)
                .ok_or(errno::ENOENT as u64)?;
            let object = &names[index].object;
            // The flat directory is mode 1777: only the owner or CAP_FOWNER unlinks.
            if !cred.owns(object.attrs()) {
                return Err(errno::EPERM as u64);
            }
            object.unlink();
            held_names::removed(NAMES, object.ino(), name.as_bytes());
            names.remove(index).object
        };
        if notify::wanted(notify::ANY) {
            notify::shared_unlinked(removed, name);
        }
        Ok(0)
    })()))
}
/// Whether `path` is of a name in /dev/shm, and the file that has the name.
pub(crate) fn named(path: &str) -> Option<Option<Arc<ShmObject>>> {
    match component(path)? {
        Ok("") => None,
        Ok(name) => Some(shm_names().iter().find(|entry| entry.name == name).map(|entry| entry.object.clone())),
        Err(_) => Some(None),
    }
}
/// The permissions of a file in memory, its st_dev, and its st_ino.
pub(crate) fn facts(object: &ShmObject) -> (crate::fs::attrs::InodeAttrs, u64, u64) {
    let (mode, uid, gid, _) = object.metadata();
    (crate::fs::attrs::InodeAttrs::of(mode, uid, gid), device(), object.ino())
}
pub fn virtual_entry(path: &str) -> Option<Option<bool>> {
    Some(match component(path)? {
        Ok("") => Some(true),
        Ok(name) => shm_names()
            .iter()
            .any(|e| e.name == name)
            .then_some(false),
        Err(_) => None,
    })
}
/// Fill `st` for the directory, or for an object, which is returned.
pub fn stat_path(path: &str, st: &mut Stat) -> Option<Result<Option<ShmFile>, u64>> {
    let name = match component(path)? {
        Ok(name) => name,
        Err(e) => return Some(Err(e)),
    };
    Some((|| {
        if name.is_empty() {
            fill_directory(st);
            Ok(None)
        } else {
            let object = shm_names()
                .iter()
                .find(|e| e.name == name)
                .map(|e| e.object.clone())
                .ok_or(errno::ENOENT as u64)?;
            let file = ShmFile::on(object, false);
            file.fill_stat(st);
            Ok(Some(file))
        }
    })())
}
pub(crate) fn mmap_source(
    descriptor: &FileDescriptor,
    prot: Protection,
    flags: MmapFlags,
) -> Option<Result<Arc<dyn IpcFile>, u64>> {
    let FdKind::Ipc(file) = &descriptor.kind else {
        return None;
    };
    if !file.as_any().is::<ShmFile>() {
        return None;
    }
    if !descriptor.readable()
        || (prot.contains(Protection::WRITE)
            && flags.contains(MmapFlags::SHARED)
            && !descriptor.writable())
    {
        return Some(Err(errno::EACCES as u64));
    }
    Some(Ok(file.clone()))
}

/// Map `file` (`mmap_source` checked the access `prot` needs) as mmap(2)
/// does; called with no lock held.
pub(crate) fn mmap_shm(
    file: Arc<dyn IpcFile>,
    addr: u64,
    len: u64,
    prot: Protection,
    flags: MmapFlags,
    offset: u64,
) -> SyscallResult {
    let Some(shm) = file.as_any().downcast_ref::<ShmFile>() else {
        return SyscallResult::Err(errno::ENODEV as u64);
    };
    let flags = match shared_memory_flags(flags.bits()) {
        Ok(flags) => flags,
        Err(e) => return SyscallResult::Err(e as u64),
    };
    // What mprotect(2) may later allow: a shared mapping writes the object, so
    // it needs a descriptor open for writing, and no seal against writes; a
    // private one writes copies.
    let shared = flags.contains(MmapFlags::SHARED);
    let writing = (shared && shm.writable).then(|| shm.object.writing_map()).flatten();
    if shared && prot.contains(Protection::WRITE) && writing.is_none() {
        return SyscallResult::Err(errno::EPERM as u64);
    }
    let may_write = !shared || writing.is_some();
    let prot = prot.implied(crate::memory::address_space::read_implies_exec());
    match super::map_range(&shm.object, addr, len, prot, flags, offset, |_| super::MappingOrigin::Mmap, may_write) {
        Ok(start) => SyscallResult::Ok(start),
        Err(e) => SyscallResult::Err(e),
    }
}

/// `flags` for a mapping of shared memory, with MAP_SHARED_VALIDATE turned
/// into the MAP_SHARED it means once its flags are checked. By mmap(2), one of
/// the mapping types is required (EINVAL), MAP_SHARED ignores flags it does
/// not know, and MAP_SHARED_VALIDATE refuses them with EOPNOTSUPP.
/// MAP_GROWSDOWN is for stacks, which shared memory cannot be (EINVAL).
fn shared_memory_flags(flags: u32) -> Result<MmapFlags, i32> {
    const TYPE: u32 = 0x3;
    const SHARED_VALIDATE: u32 = 0x3;
    const GROWSDOWN: u32 = 0x100;
    // MAP_FIXED, MAP_DENYWRITE, MAP_EXECUTABLE, MAP_LOCKED, MAP_NORESERVE,
    // MAP_POPULATE, MAP_NONBLOCK, MAP_STACK, and MAP_FIXED_NOREPLACE.
    const KNOWN: u32 = 0x10 | 0x800 | 0x1000 | 0x2000 | 0x4000 | 0x8000 | 0x10000 | 0x20000 | 0x10_0000;
    let kind = flags & TYPE;
    if kind == 0 || (kind != MmapFlags::PRIVATE.bits() && flags & GROWSDOWN != 0) {
        return Err(errno::EINVAL);
    }
    if kind != SHARED_VALIDATE {
        return Ok(MmapFlags::from_bits_truncate(flags));
    }
    if flags & !(TYPE | KNOWN) != 0 {
        return Err(errno::EOPNOTSUPP);
    }
    Ok(MmapFlags::from_bits_truncate(flags & !MmapFlags::PRIVATE.bits()))
}

pub fn access_path(
    path: &str,
    mode: u32,
    cred: &crate::fs::permissions::Credentials,
) -> Option<SyscallResult> {
    let name = match component(path)? {
        Ok(n) => n,
        Err(e) => return Some(SyscallResult::Err(e)),
    };
    Some(result((|| {
        if mode & !7 != 0 {
            return Err(errno::EINVAL as u64);
        }
        if name.is_empty() {
            return Ok(0);
        }
        let object = shm_names()
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.object.clone())
            .ok_or(errno::ENOENT as u64)?;
        let (bits, uid, gid, _) = object.metadata();
        if cred.may(crate::fs::attrs::InodeAttrs::of(bits, uid, gid), mode) {
            Ok(0)
        } else {
            Err(errno::EACCES as u64)
        }
    })()))
}

// Linux dirent64: ino@0, next-cookie@8, reclen@16, type@18, name@19.
// Monotonic inode cookies survive deletion/insertion without skipping a later
// surviving entry. Dot entries use cookies 1 and 2. A record that does not fit
// ends the batch, or is EINVAL when the batch is still empty: a record is at
// most 280 bytes, so only a `count` too small for it leaves the batch empty.
fn dirent(
    out: &mut DirentBatch,
    count: usize,
    ino: u64,
    cookie: u64,
    kind: u8,
    name: &str,
) -> Result<bool, u64> {
    if out.push(count, ino, cookie, kind, name.as_bytes()) {
        Ok(true)
    } else if out.is_empty() {
        Err(errno::EINVAL as u64)
    } else {
        Ok(false)
    }
}
/// One getdents batch, staged on the stack under the table lock, so the listing
/// has no allocation to refuse.
fn directory_entries(offset: u64, count: usize) -> Result<DirentBatch, u64> {
    let mut out = DirentBatch::new();
    if offset < 1 && !dirent(&mut out, count, FOLDER, 1, 4, ".")? {
        return Ok(out);
    }
    if offset < 2 && !dirent(&mut out, count, 1, 2, 4, "..")? {
        return Ok(out);
    }
    let names = shm_names();
    // Entries are kept in cookie order even when creators prepare their
    // candidates concurrently; cookies remain stable across unlink.
    let next = names.partition_point(|entry| entry.cookie <= offset.max(2));
    for entry in &names[next..] {
        let ino = entry.object.ino();
        if !dirent(&mut out, count, ino, entry.cookie, 8, &entry.name)? {
            break;
        }
    }
    Ok(out)
}

/// Atomic hard-link publication lets libc initialize a private temporary
/// semaphore completely before any opener can see its public name.
pub fn link_path(old: &str, new: &str) -> Option<SyscallResult> {
    let old_name = component(old);
    let new_name = component(new);
    if old_name.is_none() && new_name.is_none() {
        return None;
    }
    Some(result((|| {
        let old = old_name.ok_or(errno::EXDEV as u64)??;
        let new = new_name.ok_or(errno::EXDEV as u64)??;
        if old.is_empty() || new.is_empty() {
            return Err(errno::EPERM as u64);
        }
        let cred = crate::fs::permissions::Credentials::current(false)?;
        let mut key = String::new();
        key.try_reserve_exact(new.len())
            .map_err(|_| errno::ENOMEM as u64)?;
        key.push_str(new);
        let mut names = shm_names();
        let object = names
            .iter()
            .find(|e| e.name == old)
            .ok_or(errno::ENOENT as u64)?
            .object
            .clone();
        let (mode, uid, gid, _) = object.metadata();
        if !cred.owns(crate::fs::attrs::InodeAttrs::of(mode, uid, gid))
            && (!cred.may(crate::fs::attrs::InodeAttrs::of(mode, uid, gid), 6) || mode & 0o6000 != 0)
        {
            return Err(errno::EPERM as u64);
        }
        if names.iter().any(|e| e.name == new) {
            return Err(errno::EEXIST as u64);
        }
        names.try_reserve(1).map_err(|_| errno::ENOMEM as u64)?;
        object.link()?;
        names.push(NameEntry {
            name: key,
            object: object.clone(),
            cookie: NEXT_COOKIE.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
        });
        drop(names);
        if notify::wanted(notify::ANY) {
            notify::shared_linked(&object, new);
        }
        Ok(0)
    })()))
}
/// Whether `path` names the shared-memory directory or an object in it.
pub fn is_shm_path(path: &str) -> bool {
    component(path).is_some()
}

pub fn rename_path(old: &str, new: &str, no_replace: bool) -> Option<SyscallResult> {
    let old_name = component(old);
    let new_name = component(new);
    if old_name.is_none() && new_name.is_none() {
        return None;
    }
    Some(result((|| {
        let old = old_name.ok_or(errno::EXDEV as u64)??;
        let new = new_name.ok_or(errno::EXDEV as u64)??;
        if old.is_empty() || new.is_empty() {
            return Err(errno::EBUSY as u64);
        }
        let mut key = String::new();
        key.try_reserve_exact(new.len())
            .map_err(|_| errno::ENOMEM as u64)?;
        key.push_str(new);
        let cred = crate::fs::permissions::Credentials::current(false)?;
        let (object, over) = {
            let mut names = shm_names();
            let from = names
                .iter()
                .position(|e| e.name == old)
                .ok_or(errno::ENOENT as u64)?;
            if !cred.owns(names[from].object.attrs()) {
                return Err(errno::EPERM as u64);
            }
            let target = names.iter().position(|e| e.name == new);
            if no_replace && target.is_some() {
                return Err(errno::EEXIST as u64);
            }
            if target.is_some_and(|to| Arc::ptr_eq(&names[to].object, &names[from].object)) {
                return Ok(0);
            }
            if let Some(to) = target {
                if !cred.owns(names[to].object.attrs()) {
                    return Err(errno::EPERM as u64);
                }
            }
            names[from].name = key;
            let object = names[from].object.clone();
            let over = target.map(|to| {
                names[to].object.unlink();
                held_names::removed(NAMES, names[to].object.ino(), new.as_bytes());
                names.remove(to).object
            });
            held_names::renamed(NAMES, object.ino(), false, old.as_bytes(), new.as_bytes(), FOLDER);
            (object, over)
        };
        if notify::wanted(notify::ANY) {
            notify::shared_renamed(&object, old, new, over);
        }
        Ok(0)
    })()))
}

/// Link an unnamed O_TMPFILE description with AT_EMPTY_PATH. No public
/// name exists until its contents are initialized; failed creators leave no name.
pub fn link_fd(fd: i32, path: &str) -> Option<SyscallResult> {
    let new = match component(path)? {
        Ok(n) => n,
        Err(e) => return Some(SyscallResult::Err(e)),
    };
    Some(result((|| {
        if new.is_empty() {
            return Err(errno::EEXIST as u64);
        }
        let tid = super::memory_common::get_current_thread_id().ok_or(errno::ESRCH as u64)?;
        let file = {
            let guard = crate::process::manager();
            let (_, p) = guard
                .as_ref()
                .and_then(|m| m.find_process_by_thread(tid))
                .ok_or(errno::ESRCH as u64)?;
            let desc = p.fd_table.get(fd).ok_or(errno::EBADF as u64)?;
            let FdKind::Ipc(file) = &desc.kind else {
                return Err(errno::EXDEV as u64);
            };
            if !file
                .as_any()
                .downcast_ref::<ShmFile>()
                .is_some_and(|f| f.linkable)
            {
                return Err(errno::ENOENT as u64);
            }
            file.clone()
        };
        let object = &file
            .as_any()
            .downcast_ref::<ShmFile>()
            .ok_or(errno::EXDEV as u64)?
            .object;
        let mut key = String::new();
        key.try_reserve_exact(new.len())
            .map_err(|_| errno::ENOMEM as u64)?;
        key.push_str(new);
        let mut names = shm_names();
        if names.iter().any(|e| e.name == new) {
            return Err(errno::EEXIST as u64);
        }
        names.try_reserve(1).map_err(|_| errno::ENOMEM as u64)?;
        object.link()?;
        names.push(NameEntry {
            name: key,
            object: object.clone(),
            cookie: NEXT_COOKIE.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
        });
        drop(names);
        if notify::wanted(notify::ANY) {
            notify::shared_linked(object, new);
        }
        Ok(0)
    })()))
}

fn reserve_position(position: &IrqSafeMutex<u64>) -> u64 {
    loop {
        let mut p = position.lock();
        if *p != u64::MAX {
            let old = *p;
            *p = u64::MAX;
            return old;
        }
        drop(p);
        crate::task::scheduler::yield_current();
    }
}
fn seek_position(
    old: u64,
    size: u64,
    offset: i64,
    whence: i32,
    directory: bool,
) -> Result<u64, u64> {
    use crate::syscall::fs::{SEEK_DATA, SEEK_HOLE};
    if !directory && matches!(whence, SEEK_DATA | SEEK_HOLE) {
        let start = u64::try_from(offset).map_err(|_| errno::EINVAL as u64)?;
        return crate::fs::vfs::dense_region(size, start, whence == SEEK_DATA).map_err(Into::into);
    }
    let base = match whence {
        0 => 0,
        1 => old,
        2 if !directory => size,
        _ => return Err(errno::EINVAL as u64),
    };
    let pos = i128::from(base) + i128::from(offset);
    if !(0..=i128::from(i64::MAX)).contains(&pos) {
        return Err(errno::EINVAL as u64);
    }
    Ok(pos as u64)
}
