//! The calls of inotify(7). `fs::notify` has the watches, and what tells them.
use super::errno::{EAGAIN, EFAULT, EINVAL, ENOENT, ENOMEM, ENOTDIR};
use super::{metadata, SyscallResult};
use crate::fs::namei::{Resolved, Target};
use crate::fs::notify::{self, rules::*, Instance, Subject};
use crate::fs::permissions::Credentials;
use crate::ipc::fd::status_flags::O_RDONLY;
use crate::ipc::object::IpcFile;
use crate::ipc::wait::{wait_on, IpcDeadline, WaitEnd};
use alloc::{sync::Arc, vec::Vec};

pub struct Inotify(Arc<Instance>);

impl core::fmt::Debug for Inotify {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Inotify")
    }
}

impl Drop for Inotify {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Copy one event to `buf`: its header, and its name with the zeros after it.
fn give(buf: u64, event: &Event) -> Result<(), u64> {
    super::userptr::write_user_bytes(buf, event.header().as_ptr(), HEADER)?;
    let (mut at, mut rest) = (buf.wrapping_add(HEADER as u64), event.size() - HEADER);
    let zeros = [0; HEADER];
    for part in [event.name.as_slice(), &zeros] {
        let part = &part[..part.len().min(rest)];
        super::userptr::write_user_bytes(at, part.as_ptr(), part.len())?;
        (at, rest) = (at.wrapping_add(part.len() as u64), rest - part.len());
    }
    Ok(())
}

impl IpcFile for Inotify {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        st.st_mode = 0o600;
        st.st_nlink = 1;
        st.st_blksize = 4096;
    }

    fn link_text(&self) -> &'static str {
        "anon_inode:inotify"
    }

    /// proc_pid_fdinfo(5), without a file handle: no filesystem here makes them.
    fn describe(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        let mut n = 0;
        while let Some(watch) = self.0.watch(n) {
            let (wd, ino, device, mask) = (watch.wd, watch.ino, watch.device, watch.mask());
            writeln!(out, "inotify wd:{wd:x} ino:{ino:x} sdev:{device:x} mask:{mask:x} ignored_mask:0 ")?;
            n += 1;
        }
        Ok(())
    }

    /// Nothing to seek, and no error, as on Linux.
    fn seek(&self, _offset: i64, _whence: i32) -> Result<u64, u64> {
        Ok(0)
    }

    fn poll_events(&self) -> i16 {
        i16::from(!self.0.with_queue(|queue| queue.is_empty())) * crate::ipc::poll::events::POLLIN
    }

    fn poll_queue(&self) -> Option<Arc<crate::task::waitqueue::WaitQueue>> {
        Some(self.0.waits.clone())
    }

    fn changes(&self) -> Option<(u64, u64)> {
        Some((self.0.with_queue(|queue| queue.taken()), 0))
    }

    fn answers_empty_read(&self) -> bool {
        true
    }

    /// As many whole events as `count` bytes hold.
    fn read_with_status(&self, buf: u64, count: usize, nonblocking: bool) -> Result<u64, u64> {
        let mut done = 0;
        loop {
            match self.0.with_queue(|queue| queue.pop(count - done)) {
                Ok(Some(event)) => match give(buf.wrapping_add(done as u64), &event) {
                    Ok(()) => done += event.size(),
                    Err(_) if done != 0 => break,
                    Err(errno) => return Err(errno),
                },
                _ if done != 0 => break,
                Err(errno) => return Err(errno as u64),
                Ok(None) if nonblocking => return Err(EAGAIN as u64),
                Ok(None) => {
                    let empty = || self.0.with_queue(|queue| queue.is_empty());
                    if let WaitEnd::Interrupted(errno) = wait_on(&self.0.waits, &IpcDeadline::Never, empty) {
                        return Err(errno);
                    }
                }
            }
        }
        Ok(done as u64)
    }
}

/// FIONREAD: the bytes of the events to read, when `object` is an inotify instance.
pub(super) fn unread(object: &dyn IpcFile) -> Option<usize> {
    object.as_any().downcast_ref::<Inotify>().map(|file| file.0.with_queue(|queue| queue.bytes()))
}

fn result(result: Result<i32, u64>) -> SyscallResult {
    match result {
        Ok(value) => SyscallResult::Ok(value as u64),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// inotify_init1(2).
pub fn sys_inotify_init1(flags: u32) -> SyscallResult {
    result((|| {
        if flags & !(IN_CLOEXEC | IN_NONBLOCK) != 0 {
            return Err(EINVAL as u64);
        }
        let user = Credentials::current(true)?.euid;
        // Its drop gives back the user's share.
        let file = Inotify(Instance::new(user).map_err(|errno| errno as u64)?);
        let file = Arc::try_new(file).map_err(|_| ENOMEM as u64)?;
        super::pidfd::install(file, O_RDONLY | flags).map_err(|errno| errno as u64)
    })())
}

/// The file that a watch is put on, which the caller must be allowed to read
/// (inotify_add_watch(2), EACCES). The right is that of the very file that is then
/// watched, and `place` keeps it until it is.
fn subject(resolved: &Resolved<Vec<u8>>, cred: &Credentials) -> Result<Subject, u64> {
    let mut place = notify::place(resolved).ok_or(ENOENT as u64)?;
    let read_only = super::open_directory::O_RDONLY;
    if let (Target::Inode { ino, .. }, Some(device)) = (resolved.target, resolved.device()) {
        let (fs, node) = crate::fs::vfs::names::target(resolved)?;
        let attrs = fs.getattr(ino)?;
        super::open_directory::check_node_open_access(&*fs, ino, attrs.attrs, read_only, cred)?;
        if attrs.nlink == 0 {
            notify::nameless(&node);
        }
        place.keep(node);
        return Ok(Subject { place, device: crate::fs::vfs::device_number(device, ino), ino });
    }
    if let Some((attrs, device, ino)) = place.shared_memory().map(crate::ipc::shmem::facts) {
        super::open_directory::check_open_access(attrs, read_only, cred)?;
        return Ok(Subject { place, device, ino });
    }
    let stat = super::fs::stat_served(resolved)?;
    let attrs = crate::fs::attrs::InodeAttrs::new(stat.st_mode & 0o7777, stat.st_uid, stat.st_gid);
    super::open_directory::check_open_access(attrs, read_only, cred)?;
    Ok(Subject { place, device: stat.st_dev, ino: stat.st_ino })
}

/// inotify_add_watch(2).
pub fn sys_inotify_add_watch(fd: i32, pathname: u64, mask: u32) -> SyscallResult {
    result((|| {
        check(mask).map_err(|errno| errno as u64)?;
        let object = super::pidfd::object(fd)?;
        let file = object.as_any().downcast_ref::<Inotify>().ok_or(EINVAL as u64)?;
        if pathname == 0 {
            return Err(EFAULT as u64);
        }
        let path = super::userptr::copy_path_bytes_from_user(pathname)?;
        if path.is_empty() {
            return Err(ENOENT as u64);
        }
        let cred = Credentials::current(false)?;
        let resolved = metadata::resolve_at(super::at_path::AT_FDCWD, &path, mask & IN_DONT_FOLLOW == 0, &cred)?;
        let subject = subject(&resolved, &cred)?;
        if mask & IN_ONLYDIR != 0 && !subject.place.is_directory() {
            return Err(ENOTDIR as u64);
        }
        file.0.add(&subject, mask).map_err(|errno| errno as u64)
    })())
}

/// inotify_rm_watch(2).
pub fn sys_inotify_rm_watch(fd: i32, wd: i32) -> SyscallResult {
    result((|| {
        let object = super::pidfd::object(fd)?;
        let file = object.as_any().downcast_ref::<Inotify>().ok_or(EINVAL as u64)?;
        file.0.remove(wd).map(|()| 0).map_err(|errno| errno as u64)
    })())
}
