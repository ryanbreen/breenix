//! Open daemon handles. Only the short state updates hold spin locks.
use super::{
    io_split::{pack_dirent, Place, Transfer},
    path, FileLease, Pending, Release,
};
use crate::ipc::{fd::status_flags::O_APPEND, object::{Gather, IpcFile}};
use crate::syscall::{errno::*, synced::{self, OnSignal}, userptr};
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use spin::Mutex;
use ufs_abi::{
    payload::{Attr, Reader, MAX_WRITE},
    Op, Request,
};

pub(super) type Gate = crate::ipc::sleep_mutex::SleepMutex<()>;

pub struct UfsFile {
    /// The daemon's own mount, which the file reaches while the daemon serves
    /// it, whatever becomes of the namespace it was opened in.
    pub mount: u64,
    /// The mount the file was opened through: `mount`, or a copy of it in
    /// another mount namespace.
    pub entered: u64,
    pub node: u64,
    pub directory: bool,
    parent: u64,
    handle: Handle,
    position: Mutex<u64>,
    serial: Gate,
    mutation: Arc<Gate>,
}

/// A handle of the daemon, which its drop queues for release.
struct Handle {
    number: u64,
    /// The release, once there is a handle to release. Its memory is there
    /// before the daemon is asked for one.
    release: Option<Box<Release>>,
    opened: bool,
    lease: FileLease,
}

impl Handle {
    fn new(lease: FileLease) -> Result<Self, u64> {
        let pending = Arc::try_new(Pending {
            answer: Mutex::new(None),
        })
        .map_err(|_| ENOMEM as u64)?;
        let bytes = buffer(ufs_abi::REQUEST_HEADER + 8)?;
        let release = Box::try_new(Release {
            bytes,
            pending,
            next: None,
        })
        .map_err(|_| ENOMEM as u64)?;
        Ok(Self { number: 0, release: Some(release), opened: false, lease })
    }

    fn opened(&mut self, node: u64, number: u64) -> Result<(), u64> {
        self.number = number;
        Request {
            id: 0,
            op: Op::Release,
            node,
            payload: &number.to_le_bytes(),
        }
        .encode(&mut self.release.as_mut().ok_or(EIO as u64)?.bytes)
        .map_err(|_| EIO as u64)?;
        self.opened = true;
        Ok(())
    }
}
impl core::fmt::Debug for UfsFile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("UfsFile")
    }
}

fn empty(bytes: Vec<u8>) -> Result<(), u64> {
    if bytes.is_empty() {
        Ok(())
    } else {
        Err(EIO as u64)
    }
}
fn buffer(len: usize) -> Result<Vec<u8>, u64> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| ENOMEM as u64)?;
    bytes.resize(len, 0);
    Ok(bytes)
}

/// Whether the daemon can have taken the bytes of a write that ended with this
/// error: one that syncs with each write gives the same error for the write and
/// for the sync, and one that is gone gives none. The call then fails, as after
/// a failed flush (`synced`), also when pieces before went. Any other error
/// says that no byte was taken, and the count is of the pieces before.
fn may_have_taken(error: u64) -> bool {
    error == EIO as u64 || error == ENOTCONN as u64
}

impl UfsFile {
    pub fn open(
        mount: u64,
        node: u64,
        parent: Option<u64>,
        name: &[u8],
        flags: u32,
        mode: u32,
        cred: &crate::fs::permissions::Credentials,
    ) -> Result<Arc<Self>, u64> {
        let access = (flags & crate::ipc::fd_flags::O_PATH != 0).then_some(0);
        Self::open_with_access(mount, node, parent, name, flags, mode, cred, access)
    }

    pub fn working_directory(
        mount: u64, node: u64, parent: Option<u64>,
        cred: &crate::fs::permissions::Credentials,
    ) -> Result<Arc<Self>, u64> {
        Self::open_with_access(mount, node, parent, b"", crate::syscall::fs::O_DIRECTORY, 0, cred, Some(1))
    }

    fn open_with_access(
        mount: u64, node: u64, parent: Option<u64>, name: &[u8], flags: u32, mode: u32,
        cred: &crate::fs::permissions::Credentials, access_override: Option<u32>,
    ) -> Result<Arc<Self>, u64> {
        use crate::syscall::fs::{O_CREAT, O_DIRECTORY, O_EXCL, O_TRUNC};
        let lease = super::open_file(mount)?;
        let creating = node == 0;
        let mut handle = Handle::new(lease)?;
        let entered = mount;
        let mount = handle.lease.mount.id;
        let truncates = flags & O_TRUNC != 0;
        if flags & 3 == 3 {
            return Err(EINVAL as u64);
        }
        let attr = if creating {
            if flags & O_CREAT == 0 {
                return Err(ENOENT as u64);
            }
            if flags & O_DIRECTORY != 0 {
                return Err(ENOTDIR as u64);
            }
            let parent = parent.ok_or(ENOENT as u64)?;
            let dir = path::parent_access(mount, parent, cred, None)?;
            let gid = if dir.mode & 0o2000 != 0 {
                path::attrs(dir).gid
            } else {
                cred.egid
            };
            super::may_write(entered)?;
            let mode = crate::syscall::fifo_policy::creation_mode(mode, cred, gid, false) as u32;
            // The daemon has the file from here on, whatever fails after that.
            crate::memory::oom::only_once();
            match path::create(mount, parent, name, mode, flags & !(O_TRUNC | O_CREAT | O_EXCL)) {
                Ok((attr, number)) => {
                    handle.opened(attr.node, number)?;
                    attr
                }
                Err(e) if e == EEXIST as u64 && flags & O_EXCL == 0 => {
                    path::lookup(mount, parent, name)?
                }
                Err(e) => return Err(e),
            }
        } else {
            if flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL {
                return Err(EEXIST as u64);
            }
            path::getattr(mount, node)?
        };
        let directory = attr.mode & 0o170000 == 0o040000;
        if attr.node == 0
            || attr.size > i64::MAX as u64
            || (!directory && attr.mode & 0o170000 != 0o100000)
        {
            return Err(EIO as u64);
        }
        if directory && (flags & 3 != 0 || truncates) {
            return Err(EISDIR as u64);
        }
        if !directory && flags & O_DIRECTORY != 0 {
            return Err(ENOTDIR as u64);
        }
        // open(2) leaves O_TRUNC with O_RDONLY open. As on this kernel's own
        // filesystems, and on Linux, it truncates, and needs write permission.
        let access = access_override.unwrap_or(match flags & 3 {
            0 if truncates => 6,
            0 => 4,
            1 => 2,
            2 => 6,
            _ => return Err(EINVAL as u64),
        });
        if access & 2 != 0 {
            super::may_write(entered)?;
        }
        if flags & crate::syscall::fs::O_NOATIME != 0 && !cred.owns(path::attrs(attr)) {
            return Err(EPERM as u64);
        }
        if !handle.opened && !cred.may(path::attrs(attr), access) {
            return Err(EACCES as u64);
        }
        let mutation = handle.lease.mount.mutation_gate(attr.node)?;
        // A file just made is open, and empty.
        let truncates = truncates && !handle.opened;
        if !handle.opened {
            // O_TRUNC is performed below, after the handle has an owning object.
            // It is done with this handle, which then has to be for writing;
            // the descriptor stays read-only.
            let mut asked = flags & !O_TRUNC;
            if truncates && asked & 3 == 0 {
                asked |= 2;
            }
            let reply = path::request(mount, Op::Open, attr.node, &asked.to_le_bytes())?;
            let mut r = Reader::new(&reply);
            let number = r.u64().map_err(|_| EIO as u64)?;
            r.finish().map_err(|_| EIO as u64)?;
            handle.opened(attr.node, number)?;
        }
        let file = Self {
            mount,
            entered,
            node: attr.node,
            directory,
            parent: parent.unwrap_or(attr.node),
            handle,
            position: Mutex::new(0),
            serial: Gate::new(()),
            mutation,
        };
        // A failed allocation drops file and queues the acquired handle too.
        let file = Arc::try_new(file).map_err(|_| ENOMEM as u64)?;
        if truncates {
            crate::memory::oom::only_once();
            file.truncate(0)?;
        }
        Ok(file)
    }

    /// What the daemon says of the open file now.
    pub(crate) fn attr(&self) -> Result<Attr, u64> {
        path::getattr_open(self.mount, self.node, self.handle.number)
    }

    fn transfer_read(&self, buf: u64, count: usize, offset: u64) -> Result<u64, u64> {
        if self.directory {
            return Err(EISDIR as u64);
        }
        let mut transfer = Transfer::new(count.min(i64::MAX as usize), ufs_abi::MAX_DATA);
        let mut total = 0;
        while let Some(len) = transfer.next() {
            let result = (|| {
                let at = offset
                    .checked_add(total)
                    .filter(|n| *n <= i64::MAX as u64)
                    .ok_or(EOVERFLOW as u64)?;
                let bytes = self.read_chunk(at, len)?;
                transfer.complete(bytes.len()).map_err(|_| EIO as u64)?;
                userptr::write_user_bytes(
                    buf.checked_add(total).ok_or(EFAULT as u64)?,
                    bytes.as_ptr(),
                    bytes.len(),
                )?;
                Ok(bytes.len() as u64)
            })();
            match result {
                Ok(n) => total += n,
                Err(e) => return if total == 0 { Err(e) } else { Ok(total) },
            }
        }
        Ok(total)
    }

    fn read_chunk(&self, offset: u64, len: usize) -> Result<Vec<u8>, u64> {
        let mut payload = [0; 20];
        payload[..8].copy_from_slice(&self.handle.number.to_le_bytes());
        payload[8..16].copy_from_slice(&offset.to_le_bytes());
        payload[16..].copy_from_slice(&(len as u32).to_le_bytes());
        path::request(self.mount, Op::Read, self.node, &payload)
    }

    /// Keep a positioned vector transfer within one daemon request.
    pub(crate) fn preadv_once(&self, offset: u64, count: usize) -> Result<Vec<u8>, u64> {
        if self.directory {
            return Err(EISDIR as u64);
        }
        let length = count.min(ufs_abi::MAX_DATA);
        let bytes = self.read_chunk(offset, length)?;
        if bytes.len() > length {
            return Err(EIO as u64);
        }
        Ok(bytes)
    }

    pub(crate) fn pwritev_once(
        &self, offset: u64, count: usize, gather: impl FnOnce(usize) -> Result<Vec<u8>, u64>,
    ) -> Result<u64, u64> {
        if self.directory {
            return Err(EISDIR as u64);
        }
        let limit = crate::syscall::resource::current_fsize();
        let length = match crate::syscall::resource::write_length(offset, count.min(MAX_WRITE), limit) {
            Ok(length) => length,
            Err(error) => {
                crate::syscall::resource::signal_fsize();
                return Err(error);
            }
        };
        let bytes = gather(length)?;
        let _mutation = self.mutation.enter()?;
        self.write_piece(&bytes, offset, 0).map(|written| written as u64)
    }

    /// Write `count` bytes, which `gather` gives a range at a time, at `offset`,
    /// in as many requests as the daemon needs. It ends at the first that does
    /// not go whole, and returns what went before that.
    fn write_pieces(&self, offset: u64, count: usize, gather: &mut Gather) -> Result<u64, u64> {
        if self.directory {
            return Err(EISDIR as u64);
        }
        let limit = crate::syscall::resource::current_fsize();
        let count = crate::syscall::resource::write_length(offset, count, limit)
            .inspect_err(|_| crate::syscall::resource::signal_fsize())?;
        let mut transfer = Transfer::new(count, MAX_WRITE);
        let mut total = 0;
        while let Some(len) = transfer.next() {
            let bytes = match gather(total..total + len) {
                Ok(bytes) => bytes,
                Err(error) if total == 0 => return Err(error),
                Err(_) => break,
            };
            match self.write_piece(&bytes, offset, total) {
                Ok(n) => {
                    transfer.complete(n).map_err(|_| EIO as u64)?;
                    total += n;
                }
                Err(error) if total == 0 || may_have_taken(error) => return Err(error),
                Err(_) => break,
            }
        }
        Ok(total as u64)
    }

    /// Ask the daemon to write `bytes`, `past` bytes after `offset`.
    fn write_piece(&self, bytes: &[u8], offset: u64, past: usize) -> Result<usize, u64> {
        let at = offset
            .checked_add(past as u64)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or(EFBIG as u64)?;
        let mut payload = buffer(16 + bytes.len())?;
        payload[..8].copy_from_slice(&self.handle.number.to_le_bytes());
        payload[8..16].copy_from_slice(&at.to_le_bytes());
        payload[16..].copy_from_slice(bytes);
        let reply = path::request_until(self.mount, Op::Write, self.node, &payload, OnSignal::EndsUntilTaken)?;
        let mut r = Reader::new(&reply);
        let n = r.u32().map_err(|_| EIO as u64)? as usize;
        r.finish().map_err(|_| EIO as u64)?;
        if n > bytes.len() { Err(EIO as u64) } else { Ok(n) }
    }

    /// One write(2) or writev(2) of `count` bytes by a description with the
    /// status flags `status`. No other use of the description comes between.
    pub(crate) fn write_call(&self, count: usize, status: u32, gather: &mut Gather) -> Result<u64, u64> {
        let _serial = self.serial.enter()?;
        let mut position = *self.position.lock();
        let result = self.write_from(&mut position, count, status, gather);
        *self.position.lock() = position;
        result
    }

    /// `write_call` that leaves the description's position alone (pwritev2(2) with an
    /// offset). `status` has O_APPEND.
    pub(crate) fn append_call(&self, count: usize, status: u32, gather: &mut Gather) -> Result<u64, u64> {
        self.write_from(&mut 0, count, status, gather)
    }

    fn write_from(&self, position: &mut u64, count: usize, status: u32, gather: &mut Gather) -> Result<u64, u64> {
        synced::whole(
            position,
            |position| {
                let _mutation = self.mutation.enter()?;
                let start = if status & O_APPEND != 0 { self.attr()?.size } else { *position };
                let written = self.write_pieces(start, count, gather)?;
                *position = start + written;
                Ok(written)
            },
            |_, bytes| synced::flushed(status, bytes, |_| self.sync_written()),
        )
    }

    pub fn pread(&self, buf: u64, count: usize, offset: u64) -> Result<u64, u64> {
        self.transfer_read(buf, count, offset)
    }
    pub fn pwrite(&self, buf: u64, count: usize, offset: u64, append: bool) -> Result<u64, u64> {
        let _mutation = self.mutation.enter()?;
        let offset = if append {
            self.attr()?.size
        } else {
            offset
        };
        // Each request's bytes are copied by themselves, so that the kernel does
        // not hold all of them.
        self.write_pieces(offset, count, &mut |part| {
            let mut bytes = buffer(part.len())?;
            let from = buf.checked_add(part.start as u64).ok_or(EFAULT as u64)?;
            userptr::read_user_bytes(bytes.as_mut_ptr(), from, part.len())?;
            Ok(bytes)
        })
    }
    pub fn sync(&self) -> Result<(), u64> {
        self.flush(OnSignal::Ends)
    }
    /// The sync that ends a call which has written.
    pub(crate) fn sync_written(&self) -> Result<(), u64> {
        self.flush(OnSignal::Waits)
    }
    fn flush(&self, signal: OnSignal) -> Result<(), u64> {
        empty(path::request_until(
            self.mount,
            Op::Fsync,
            self.node,
            &self.handle.number.to_le_bytes(),
            signal,
        )?)
    }
}

impl IpcFile for UfsFile {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn fill_stat(&self, stat: &mut crate::syscall::fs::Stat) {
        // fstat obtains size, ownership and times through its fallible daemon path.
        stat.st_dev = 0x8000_0000_0000_0000 | self.mount;
        stat.st_ino = self.node;
        stat.st_mode = if self.directory { 0o040000 } else { 0o100000 };
    }
    fn statfs_magic(&self) -> u64 {
        ufs_abi::payload::MAGIC as u64
    }
    fn poll_events(&self) -> i16 {
        1 | 4
    }
    fn changes(&self) -> Option<(u64, u64)> {
        Some((0, 0))
    }
    fn truncate(&self, len: u64) -> Result<(), u64> {
        if self.directory {
            return Err(EISDIR as u64);
        }
        let _mutation = self.mutation.enter()?;
        if len > crate::syscall::resource::current_fsize() {
            crate::syscall::resource::signal_fsize();
            return Err(EFBIG as u64);
        }
        let mut payload = [0; 16];
        payload[..8].copy_from_slice(&len.to_le_bytes());
        payload[8..].copy_from_slice(&self.handle.number.to_le_bytes());
        let bytes = path::request(self.mount, Op::Setattr, self.node, &payload)?;
        let attr = Attr::decode(&bytes).map_err(|_| EIO as u64)?;
        if attr.node != self.node || attr.size != len {
            return Err(EIO as u64);
        }
        Ok(())
    }
    fn read(&self, buf: u64, count: usize) -> Result<u64, u64> {
        let _serial = self.serial.enter()?;
        let pos = *self.position.lock();
        let n = self.transfer_read(buf, count, pos)?;
        *self.position.lock() = pos + n;
        Ok(n)
    }
    fn seek(&self, offset: i64, whence: i32) -> Result<u64, u64> {
        use crate::syscall::fs::{SEEK_DATA, SEEK_HOLE};
        let _serial = self.serial.enter()?;
        if !self.directory && matches!(whence, SEEK_DATA | SEEK_HOLE) {
            let start = u64::try_from(offset).map_err(|_| EINVAL as u64)?;
            let size = self.attr()?.size;
            let pos = crate::fs::vfs::dense_region(size, start, whence == SEEK_DATA)?;
            *self.position.lock() = pos;
            return Ok(pos);
        }
        let base = match whence {
            0 => 0,
            1 => *self.position.lock(),
            2 if !self.directory => self.attr()?.size,
            _ => return Err(EINVAL as u64),
        };
        let pos = (base as i128 + offset as i128)
            .try_into()
            .map_err(|_| EINVAL as u64)?;
        if !self.directory && pos > i64::MAX as u64 {
            return Err(EINVAL as u64);
        }
        *self.position.lock() = pos;
        Ok(pos)
    }
    fn getdents(&self, dirp: u64, count: usize) -> Result<u64, u64> {
        if !self.directory {
            return Err(ENOTDIR as u64);
        }
        if count == 0 {
            return Err(EINVAL as u64);
        }
        let _serial = self.serial.enter()?;
        let mut place = Place::at(*self.position.lock());
        let mut out = buffer(count.min(ufs_abi::MAX_DATA))?;
        let mut used = 0;
        while place.dots < 2 {
            let (ino, name): (u64, &[u8]) = if place.dots == 0 {
                (self.node, b".")
            } else {
                (self.parent, b"..")
            };
            let next = Place { dots: place.dots + 1, ..place };
            let Some(n) = pack_dirent(&mut out[used..], ino, next.position(), 4, name) else {
                break;
            };
            used += n;
            place = next;
        }
        if place.dots >= 2 {
            let reply = path::request(self.mount, Op::Readdir, self.node, &place.cookie.to_le_bytes());
            match reply {
                Ok(bytes) => {
                    let mut r = Reader::new(&bytes);
                    let mut consumed = 0;
                    while consumed < bytes.len() {
                        let next = r.u64().map_err(|_| EIO as u64)?;
                        let node = r.u64().map_err(|_| EIO as u64)?;
                        let mode = r.u32().map_err(|_| EIO as u64)?;
                        let name = r.name().map_err(|_| EIO as u64)?;
                        consumed += 22 + name.len();
                        let resume = place.after(next).ok_or(EIO as u64)?;
                        let kind = match mode & 0o170000 {
                            0o040000 => 4,
                            0o100000 => 8,
                            _ => return Err(EIO as u64),
                        };
                        if node == 0 {
                            return Err(EIO as u64);
                        }
                        let Some(n) = pack_dirent(&mut out[used..], node, resume.position(), kind, name)
                        else {
                            break;
                        };
                        used += n;
                        place = resume;
                    }
                    if used == 0 && !bytes.is_empty() {
                        return Err(EINVAL as u64);
                    }
                }
                Err(e) if used == 0 => return Err(e),
                Err(_) => {}
            }
        }
        if used == 0 && place.dots < 2 {
            return Err(EINVAL as u64);
        }
        userptr::write_user_bytes(dirp, out.as_ptr(), used)?;
        *self.position.lock() = place.position();
        Ok(used as u64)
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        let Some(mut release) = self.release.take().filter(|_| self.opened) else {
            return;
        };
        let mount = &self.lease.mount;
        {
            let mut state = mount.state.lock();
            if state.dead || state.detached {
                return;
            }
            release.next = state.releases.take();
            state.releases = Some(release);
        }
        mount.defer();
    }
}
