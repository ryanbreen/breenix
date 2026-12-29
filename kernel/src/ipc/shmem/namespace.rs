//! /dev/shm hooks and descriptor methods shared by both syscall dispatchers.
use super::ShmObject;
use crate::fs::vfs::mount_table::MountHold;
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::object::{Deliver, DirentBatch, IpcFile};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::sync::{SleepGuard, SleepLock};
use crate::memory::vma::{MmapFlags, Protection};
use crate::syscall::{errno, fs::Stat, SyscallResult};
use alloc::{string::String, sync::Arc, vec::Vec};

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
fn device() -> u64 {
    crate::fs::vfs::mount::find_mount("/dev")
        .and_then(crate::fs::vfs::mount::device_id)
        .unwrap_or(0)
}
fn fill_directory(st: &mut Stat) {
    st.st_dev = device();
    st.st_ino = 0x1000;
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
    position: IrqSafeMutex<u64>,
    /// memfd_create(2)'s name for it, which only /proc shows.
    memfd: Option<Vec<u8>>,
}
impl core::fmt::Debug for ShmFile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ShmFile")
            .field("object", &self.object)
            .finish()
    }
}
impl ShmFile {
    /// A memory object of the caller's under no name in /dev/shm, open for
    /// reading and writing, with the 0777 that Linux gives it.
    pub(crate) fn memfd(name: Vec<u8>) -> Result<Self, u64> {
        let cred = crate::fs::permissions::Credentials::current(false)?;
        let object = ShmObject::new(0, 0o777, cred.euid, cred.egid)?;
        object.unlink();
        Ok(Self { object, writable: true, linkable: false, position: IrqSafeMutex::new(0), memfd: Some(name) })
    }
    /// Up to `count` bytes from `at`.
    fn copied(&self, at: u64, count: usize) -> Result<Vec<u8>, u64> {
        let _io = self.object.io_guard();
        let len = (count as u64)
            .min(self.object.size().saturating_sub(at))
            .min(64 * 1024) as usize;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| errno::ENOMEM as u64)?;
        bytes.resize(len, 0);
        let mut done = 0;
        while done < len {
            let offset = at + done as u64;
            let part =
                (len - done).min((super::PAGE_SIZE - offset % super::PAGE_SIZE) as usize);
            if let Some(frame) = self.object.frame_at(offset) {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        (crate::memory::physical_memory_offset().as_u64()
                            + frame.start_address().as_u64()
                            + offset % super::PAGE_SIZE)
                            as *const u8,
                        bytes.as_mut_ptr().add(done),
                        part,
                    );
                }
                super::release_frame(frame);
            }
            done += part;
        }
        Ok(bytes)
    }
    /// Write `bytes` at `at`, or after the last byte: how many, and from where.
    fn put(&self, at: Option<u64>, bytes: &[u8]) -> Result<(u64, u64), u64> {
        let _io = self.object.io_guard();
        let start = at.unwrap_or_else(|| self.object.size());
        if bytes.is_empty() {
            return Ok((0, start));
        }
        let end = start
            .checked_add(bytes.len() as u64)
            .filter(|v| *v <= i64::MAX as u64)
            .ok_or(errno::EFBIG as u64)?;
        if end > self.object.size() && end > crate::syscall::resource::current_fsize() {
            crate::syscall::resource::signal_fsize();
            return Err(errno::EFBIG as u64);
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
                return if done == 0 { Err(e) } else { Ok((done as u64, start)) };
            }
            done += part;
        }
        Ok((done as u64, start))
    }
    pub(crate) fn memfd_name(&self) -> Option<&[u8]> {
        self.memfd.as_deref()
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
    }
    fn chmod(&self, mode: u32, cred: &crate::fs::permissions::Credentials) -> Result<(), u64> {
        self.object.chmod(mode, cred)
    }
    fn chown(
        &self,
        uid: u32,
        gid: u32,
        cred: &crate::fs::permissions::Credentials,
    ) -> Result<(), u64> {
        self.object.chown(uid, gid, cred)
    }
    fn seek(&self, offset: i64, whence: i32) -> Result<u64, u64> {
        let old = reserve_position(&self.position);
        let result = seek_position(old, self.object.size(), offset, whence, false);
        *self.position.lock() = result.as_ref().copied().unwrap_or(old);
        result
    }
    fn read(&self, buf: u64, count: usize) -> Result<u64, u64> {
        let old = reserve_position(&self.position);
        let result = self.copied(old, count).and_then(|bytes| {
            crate::syscall::userptr::write_user_bytes(buf, bytes.as_ptr(), bytes.len())
                .map_err(|_| errno::EFAULT as u64)?;
            Ok(bytes.len() as u64)
        });
        *self.position.lock() = old + result.as_ref().copied().unwrap_or(0);
        result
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
        self.put(Some(offset), bytes).map(|(written, _)| written)
    }
    fn write_buffer_size(&self, requested: usize) -> usize {
        // Return a short write rather than allocate a request-sized kernel copy.
        // The accepted prefix still uses one position reservation and io_guard.
        requested.min(64 * 1024)
    }
    fn write(&self, bytes: &[u8], append: bool) -> Result<u64, u64> {
        let old = reserve_position(&self.position);
        let result = self.put((!append).then_some(old), bytes);
        *self.position.lock() = result.as_ref().map_or(old, |(written, start)| start + written);
        result.map(|(written, _)| written)
    }
    fn truncate(&self, len: u64) -> Result<(), u64> {
        let _io = self.object.io_guard();
        if !self.writable {
            return Err(errno::EINVAL as u64);
        }
        if len > self.object.size() && len > crate::syscall::resource::current_fsize() {
            crate::syscall::resource::signal_fsize();
            return Err(errno::EFBIG as u64);
        }
        self.object.resize_locked(len)
    }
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
    fn install(mut self, descriptor: FileDescriptor) -> Result<u64, u64> {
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
pub fn open_path(path: &str, flags: u32, mode: u32, through: Option<&MountHold>) -> Option<SyscallResult> {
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
                let file = Arc::try_new(ShmFile {
                    object,
                    writable: true,
                    linkable: flags & O_EXCL == 0,
                    position: IrqSafeMutex::new(0),
                    memfd: None,
                })
                .map_err(|_| errno::ENOMEM as u64)?;
                return slot.install(FileDescriptor::try_opened(FdKind::Ipc(file), flags)?);
            }
            if flags & 3 != 0 || flags & (O_CREAT | O_TRUNC) != 0 {
                return Err(errno::EISDIR as u64);
            }
            let file = Arc::try_new(ShmDirectory {
                cookie: IrqSafeMutex::new(0),
            })
            .map_err(|_| errno::ENOMEM as u64)?;
            let entry = FileDescriptor::try_opened(FdKind::Ipc(file), flags)?;
            return slot.install(entry.on_mount(through.map(MountHold::again)));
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
                if flags & crate::syscall::fs::O_NOATIME != 0 && !cred.owns(uid) {
                    return Err(errno::EPERM as u64);
                }
                if !cred.may(crate::fs::attrs::InodeAttrs::new(mode, uid, gid), wanted) {
                    return Err(errno::EACCES as u64);
                }
                let file = Arc::try_new(ShmFile {
                    object: object.clone(),
                    writable: flags & 3 != 0,
                    linkable: false,
                    position: IrqSafeMutex::new(0),
                    memfd: None,
                })
                .map_err(|_| errno::ENOMEM as u64)?;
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
                let file = Arc::try_new(ShmFile {
                    object: object.clone(),
                    writable: flags & 3 != 0,
                    linkable: false,
                    position: IrqSafeMutex::new(0),
                    memfd: None,
                })
                .map_err(|_| errno::ENOMEM as u64)?;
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
        slot.install(descriptor)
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
            if !cred.owns(object.metadata().1) {
                return Err(errno::EPERM as u64);
            }
            object.unlink();
            names.remove(index)
        };
        drop(removed);
        Ok(0)
    })()))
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
            let file = ShmFile {
                object,
                writable: false,
                linkable: false,
                position: IrqSafeMutex::new(0),
                memfd: None,
            };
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
    // it needs a descriptor open for writing; a private one writes copies.
    let may_write = !flags.contains(MmapFlags::SHARED) || shm.writable;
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
        if cred.may(crate::fs::attrs::InodeAttrs::new(bits, uid, gid), mode) {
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
    if offset < 1 && !dirent(&mut out, count, 0x1000, 1, 4, ".")? {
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
        if !cred.owns(uid)
            && (!cred.may(crate::fs::attrs::InodeAttrs::new(mode, uid, gid), 6) || mode & 0o6000 != 0)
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
            object,
            cookie: NEXT_COOKIE.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
        });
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
        let removed = {
            let mut names = shm_names();
            let from = names
                .iter()
                .position(|e| e.name == old)
                .ok_or(errno::ENOENT as u64)?;
            if !cred.owns(names[from].object.metadata().1) {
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
                if !cred.owns(names[to].object.metadata().1) {
                    return Err(errno::EPERM as u64);
                }
            }
            names[from].name = key;
            target.map(|to| {
                names[to].object.unlink();
                names.remove(to)
            })
        };
        drop(removed);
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
