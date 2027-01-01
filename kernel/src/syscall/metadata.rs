//! Mode and ownership updates through the filesystem interface.

use super::{errno::*, SyscallResult};
use crate::fs::{namei, notify::rules::IN_ATTRIB, permissions::Credentials};
use crate::fs::vfs::{self, FileSystem, attributes::{attribute_change, AttributeChange as Change}, mount_table::MountPin};
use crate::fs::devfs::DeviceType;
use crate::ipc::{fd::{FdTableInner, FileDescriptor}, FdKind};

use super::at_path::AT_FDCWD;
use alloc::sync::Arc;
const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
pub(crate) const AT_EMPTY_PATH: u32 = 0x1000;

pub(crate) fn descriptor_entry(fd: i32) -> Result<FileDescriptor, u64> {
    snapshot(fd, FdTableInner::get, |_| ()).map(|(entry, ())| entry)
}

pub(crate) fn io_entry(fd: i32) -> Result<FileDescriptor, u64> {
    snapshot(fd, FdTableInner::get_io, |_| ()).map(|(entry, ())| entry)
}

/// The entry, and what else the caller needs of the process under that lock.
fn snapshot<T>(
    fd: i32,
    lookup: fn(&FdTableInner, i32) -> Option<&FileDescriptor>,
    also: impl FnOnce(&crate::process::Process) -> T,
) -> Result<(FileDescriptor, T), u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let guard = crate::process::manager();
    let (_, process) = guard.as_ref().and_then(|m| m.find_process_by_thread(tid)).ok_or(EBADF as u64)?;
    let entry = lookup(&process.fd_table, fd).ok_or(EBADF as u64)?;
    Ok((entry.try_snapshot().map_err(|error| error as u64)?, also(process)))
}

/// `directory` with the caller's credentials, which fchdir checks it by.
pub(crate) fn directory_and_credentials(fd: i32) -> Result<(namei::WorkingDir, Credentials), u64> {
    let (entry, cred) = snapshot(fd, FdTableInner::get, |process| Credentials::of(process, false))?;
    Ok((directory_of(entry)?, cred))
}

pub(crate) fn directory(fd: i32) -> Result<namei::WorkingDir, u64> {
    directory_of(descriptor_entry(fd)?)
}

/// The directory an open descriptor holds; ENOTDIR for a non-directory.
pub(crate) fn directory_of(fd: FileDescriptor) -> Result<namei::WorkingDir, u64> {
    directory_with_cache(fd, vfs::path_cache::OpenCache::Fill)
}

fn directory_with_cache(fd: FileDescriptor, cache: vfs::path_cache::OpenCache) -> Result<namei::WorkingDir, u64> {
    if let Some(path) = fd.kind.virtual_directory() {
        let mount = fd.mount().map(|held| held.id());
        return Ok(namei::WorkingDir::Virtual { mount, path: super::exec::copy_string(path)? });
    }
    if let FdKind::Ipc(ref object) = fd.kind {
        if let Some(file) = object.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>() {
            if !file.directory { return Err(ENOTDIR as u64); }
            return Ok(namei::WorkingDir::User { mount: file.entered, node: file.node, handle: object.clone() });
        }
    }
    let FdKind::Directory(dir) = fd.kind else {
        return Err(ENOTDIR as u64);
    };
    let (mount, dir) = {
        let dir = dir.lock();
        (namei::Mount(dir.namespace_mount), dir.open.node.clone())
    };
    if cache.attrs(dir.filesystem.as_ref(), dir.ino)?.kind != vfs::NodeKind::Directory {
        return Err(ENOTDIR as u64);
    }
    Ok(namei::WorkingDir::Fs { mount, dir })
}

pub(crate) fn resolve_at(
    fd: i32,
    path: &[u8],
    follow: bool,
    cred: &Credentials,
) -> Result<namei::Resolved<alloc::vec::Vec<u8>>, u64> {
    let start = super::at_path::directory_start(fd, namei::from_root(path, cred), directory)?;
    namei::resolve_from(path, follow, start, cred)
}

/// `resolve_at` for an O_CREAT open without O_EXCL
/// (`namei::resolve_open_create_from`): an absent result is unverified.
pub(crate) fn resolve_open_create_at(
    fd: i32,
    path: &[u8],
    follow: bool,
    cred: &Credentials,
) -> Result<namei::Resolved<alloc::vec::Vec<u8>>, u64> {
    let start = super::at_path::directory_start(fd, namei::from_root(path, cred), directory)?;
    namei::resolve_open_create_from(path, follow, start, cred)
}

pub(crate) fn resolve_attrs_at(
    fd: i32,
    path: &[u8],
    follow: bool,
    cred: &Credentials,
) -> Result<namei::Resolved<alloc::vec::Vec<u8>>, u64> {
    let start = super::at_path::directory_start(fd, namei::from_root(path, cred), directory)?;
    namei::resolve_attrs_from(path, follow, start, cred)
}

pub(crate) fn directory_open_start_at(
    fd: i32,
    path: &[u8],
    cred: &Credentials,
) -> Result<Option<namei::WorkingDir>, u64> {
    held_start(fd, namei::from_root(path, cred), |fd| {
        directory_with_cache(descriptor_entry(fd)?, vfs::path_cache::OpenCache::ExistingOnly)
    })
}

/// `directory_start`, with the working directory for a name relative to it: a
/// lookup of one name can then start in the directory it holds, as it does
/// below a descriptor, and need not name every directory above.
fn held_start(
    fd: i32,
    absolute: bool,
    lookup: impl FnOnce(i32) -> Result<namei::WorkingDir, u64>,
) -> Result<Option<namei::WorkingDir>, u64> {
    if fd == AT_FDCWD && !absolute {
        return namei::try_current_working_dir().map(Some);
    }
    super::at_path::directory_start(fd, absolute, lookup)
}

pub(crate) enum StatTarget<'a> {
    Cached(usize, &'a crate::fs::vfs::NodeAttrs),
    Walked(namei::Resolved<alloc::vec::Vec<u8>>),
}

/// The attributes come from the cache through `room`, or with the walk's answer.
pub(crate) fn resolve_stat_at<'a>(
    fd: i32,
    path: &[u8],
    follow: bool,
    cred: &Credentials,
    room: &'a mut core::mem::MaybeUninit<crate::fs::vfs::NodeAttrs>,
) -> Result<StatTarget<'a>, u64> {
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();
    let start = held_start(fd, path.starts_with(b"/"), directory)?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_STAT_R_START);
    if let Some((device, attrs)) = namei::cached_stat_from(path, follow, start.as_ref(), cred, room) {
        return Ok(StatTarget::Cached(device, attrs));
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.skip();
    let walked = namei::resolve_attrs_from(path, follow, start, cred).map(StatTarget::Walked);
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_STAT_R_WALK);
    walked
}

pub(crate) fn resolve_create_at(fd: i32, path: &[u8], cred: &Credentials) -> Result<namei::Resolved<alloc::vec::Vec<u8>>, u64> {
    let start = super::at_path::directory_start(fd, path.starts_with(b"/"), directory)?;
    namei::resolve_create_from(path, start, cred)
}

fn update(fs: &dyn FileSystem, node: &vfs::VNode, change: Change, cred: &Credentials) -> SyscallResult {
    let ino = node.ino;
    // Bound metadata contention so the syscall returns to signal delivery.
    for _ in 0..16 {
        let attrs = match fs.getattr(ino) {
            Ok(attrs) => attrs,
            Err(error) => return SyscallResult::Err(error.into()),
        };
        // chmod(2) and chown(2): EPERM on an immutable or append-only file.
        if let Err(error) = crate::fs::attrs::inode_flags::may_change(attrs.flags) {
            return SyscallResult::Err(error as u64);
        }
        let request = match attribute_change(attrs.attrs, change, cred) {
            Ok(request) => request,
            Err(error) => return SyscallResult::Err(error.into()),
        };
        if matches!(change, Change::Owner(..)) {
            if let Err(error) = vfs::capability::end(node) {
                return SyscallResult::Err(error.into());
            }
        }
        match fs.setattr(ino, request) {
            Err(error) if error.0 == EAGAIN => continue,
            Ok(()) => return SyscallResult::Ok(0),
            Err(error) => return SyscallResult::Err(error.into()),
        }
    }
    SyscallResult::Err(EAGAIN as u64)
}

fn fifo(entry: &Arc<spin::Mutex<crate::ipc::fifo::FifoEntry>>) -> Result<Inode, u64> {
    let handle = entry.lock().handle.clone().ok_or(EIO as u64)?;
    vfs::names::held(&handle).map_err(Into::into)
}

/// What inotify(7) calls the change. chown(2) of neither ID is none.
fn event(change: Change) -> u32 {
    if matches!(change, Change::Owner(None, None)) { 0 } else { IN_ATTRIB }
}

fn pathname(fd: i32, pathname: u64, follow: bool, empty: bool, change: Change) -> SyscallResult {
    let path = match super::userptr::copy_path_bytes_from_user(pathname) {
        Ok(path) => path,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // path_resolution(7): an empty path is ENOENT, whatever `fd` holds.
    if path.is_empty() {
        return match (empty, fd) {
            (false, _) => SyscallResult::Err(ENOENT as u64),
            (true, AT_FDCWD) => by_cwd(change),
            (true, _) => by_handle(fd, change),
        };
    }
    let cred = match Credentials::current(false) {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let resolved = match resolve_at(fd, &path, follow, &cred) {
        Ok(r) => r,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // proc_pid_fd(5): the link leads to the open object itself.
    if let (namei::Target::Virtual, Some(held)) = (resolved.target, resolved.held.as_ref()) {
        return match held.try_snapshot() {
            Ok(entry) => super::fs::tell_at(by_entry(&entry, change), &resolved, event(change)),
            Err(errno) => SyscallResult::Err(errno as u64),
        };
    }
    if resolved.is_absent() {
        return SyscallResult::Err(ENOENT as u64);
    }
    if let Err(errno) = resolved.may_change() {
        return SyscallResult::Err(errno);
    }
    if let Some(object) = shared_memory(&resolved) {
        return super::fs::tell_at(in_memory(&object, change), &resolved, event(change));
    }
    if let Some(node) = DevNode::at(&resolved) {
        return super::fs::tell_at(node.change(change, &cred), &resolved, event(change));
    }
    if resolved.mount().is_none() {
        return SyscallResult::Err(EOPNOTSUPP as u64);
    }
    match vfs::names::target(&resolved) {
        Ok((fs, node)) => super::fs::tell_at(update(fs.as_ref(), &node, change, &cred), &resolved, event(change)),
        Err(error) => SyscallResult::Err(error.into()),
    }
}

/// A node of /dev, which keeps an owner, a mode, and times.
pub(crate) enum DevNode {
    Device(DeviceType),
    Slave(Arc<crate::tty::pty::PtyPair>),
}

impl DevNode {
    /// The one that a walk ended at.
    pub(crate) fn at(resolved: &namei::Resolved<alloc::vec::Vec<u8>>) -> Option<Self> {
        Self::named(resolved.virtual_path()?)
    }

    fn named(path: &str) -> Option<Self> {
        let name = path.strip_prefix("/dev/")?;
        match name.strip_prefix("pts/") {
            Some(number) => crate::fs::devptsfs::lookup(number).and_then(crate::tty::pty::get).map(Self::Slave),
            None => crate::fs::devfs::lookup(name).map(|node| Self::Device(node.device_type)),
        }
    }

    /// The one that a descriptor is open on. What is open keeps its number in what fstat(2) says.
    fn of(entry: &FileDescriptor) -> Option<Self> {
        match &entry.kind {
            FdKind::Device(device) => Some(Self::Device(*device)),
            FdKind::StdIo(_) => Some(Self::Device(DeviceType::Console)),
            FdKind::PtySlave(pair) => Some(Self::Slave(pair.clone())),
            FdKind::Ipc(object) => {
                let mut stat = super::fs::Stat::zeroed();
                super::fs::named_stat(object.as_ref(), &mut stat);
                let is_device = matches!(stat.st_mode & 0o170000, 0o020000 | 0o060000);
                let node = crate::fs::devfs::lookup_by_inode(stat.st_ino).filter(|_| is_device && stat.st_dev == vfs::mount::DEVFS_DEVICE)?;
                Some(Self::Device(node.device_type))
            }
            _ => None,
        }
    }

    fn change(&self, change: Change, cred: &Credentials) -> SyscallResult {
        match self {
            Self::Device(device) => crate::fs::devfs::changed::change(*device, change, cred),
            Self::Slave(pair) => pair.change_slave_metadata(change, cred),
        }.map_or_else(SyscallResult::Err, |()| SyscallResult::Ok(0))
    }

    pub(crate) fn set_times(
        &self, atime: Option<vfs::Timestamp>, mtime: Option<vfs::Timestamp>, cred: &Credentials, access: vfs::attributes::TimesAccess,
    ) -> Result<(), u64> {
        match self {
            Self::Device(device) => crate::fs::devfs::changed::set_times(*device, atime, mtime, cred, access),
            Self::Slave(pair) => pair.set_slave_times(atime, mtime, cred, access),
        }
    }
}

/// The file of /dev/shm that a walk ended at.
pub(crate) fn shared_memory(resolved: &namei::Resolved<alloc::vec::Vec<u8>>) -> Option<Arc<crate::ipc::shmem::ShmObject>> {
    crate::ipc::shmem::named(resolved.virtual_path()?).flatten()
}

fn in_memory(object: &crate::ipc::shmem::ShmObject, change: Change) -> SyscallResult {
    Credentials::current(false).and_then(|cred| object.change(change, &cred))
        .map_or_else(SyscallResult::Err, |()| SyscallResult::Ok(0))
}

type Inode = (Arc<dyn FileSystem>, Arc<vfs::VNode>);

/// The working directory, for a change of its attributes, and the use of its mount, which
/// another thread of the process can leave meanwhile.
pub(crate) fn cwd_inode(cred: &Credentials) -> Result<(Inode, Option<MountPin>), u64> {
    let dir = namei::current_working_dir();
    let on = match &dir {
        namei::WorkingDir::Fs { mount, .. } => Some(vfs::mount::pin(mount.0)?),
        _ => None,
    };
    let target = match dir {
        namei::WorkingDir::Root => {
            let root = namei::Mount::root(cred.space);
            vfs::mount::may_write(root.0)
                .and_then(|()| vfs::mount::filesystem(root.0))
                .and_then(|fs| fs.open(root.root_inode()).map(|node| ((*fs).clone(), node)))
        }
        namei::WorkingDir::Fs { mount, dir } => {
            vfs::mount::may_write(mount.0).and_then(|()| vfs::names::held(&dir))
        }
        namei::WorkingDir::Virtual { mount, .. } => {
            mount.map_or(Ok(()), vfs::mount::may_write)?;
            return Err(EOPNOTSUPP as u64);
        }
        namei::WorkingDir::User { .. } => return Err(EOPNOTSUPP as u64),
    };
    target.map(|inode| (inode, on)).map_err(Into::into)
}

/// What a change of an open file's times is made to.
pub(crate) enum Timed<'a> {
    Memory(&'a crate::ipc::shmem::ShmObject),
    Node(DevNode),
    Inode(Inode),
}

pub(crate) fn timed(entry: &FileDescriptor) -> Result<Timed<'_>, u64> {
    entry.may_change()?;
    match super::fs::memory_file(entry) {
        Some(file) => Ok(Timed::Memory(file.object())),
        // A node on a disk keeps its own.
        None => match DevNode::of(entry).filter(|_| entry.namespace_node.is_none()) {
            Some(_) if entry.terminal_revoked() => Err(EIO as u64),
            Some(node) => Ok(Timed::Node(node)),
            None => entry_inode(entry).map(Timed::Inode),
        },
    }
}

/// The inode of an open file, for a change of its attributes.
fn entry_inode(entry: &FileDescriptor) -> Result<Inode, u64> {
    if let Some(handle) = &entry.namespace_node {
        return vfs::names::held(handle).map_err(Into::into);
    }
    match &entry.kind {
        FdKind::RegularFile(file) => Ok((file.open.fs.clone(), file.open.node.clone())),
        FdKind::Directory(dir) => {
            let dir = dir.lock();
            Ok((dir.open.fs.clone(), dir.open.node.clone()))
        }
        FdKind::FifoRead(_, _, entry) | FdKind::FifoWrite(_, _, entry) | FdKind::FifoReadWrite(_, _, entry) => {
            fifo(entry)
        }
        _ => Err(EOPNOTSUPP as u64),
    }
}

// AT_EMPTY_PATH selects the held object, without searching a pathname.
fn by_cwd(change: Change) -> SyscallResult {
    let cred = match Credentials::current(false) {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    match cwd_inode(&cred) {
        Ok(((fs, node), _on)) => update(fs.as_ref(), &node, change, &cred),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// fchown(2) and fchmod(2), which an O_PATH descriptor refuses (open(2)).
fn by_fd(fd: i32, change: Change) -> SyscallResult {
    match io_entry(fd) {
        Ok(entry) => crate::fs::notify::after(&entry, by_entry(&entry, change), event(change)),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// fchownat(2) and fchmodat2(2) with AT_EMPTY_PATH, which take an O_PATH descriptor for
/// what it holds, a symbolic link included.
fn by_handle(fd: i32, change: Change) -> SyscallResult {
    let entry = match descriptor_entry(fd) { Ok(entry) => entry, Err(e) => return SyscallResult::Err(e) };
    // Without an inode it holds a name in /dev or /proc, of which `pathname` changes no more
    // than a file of /dev/shm either.
    if entry.status_flags() & crate::ipc::fd_flags::O_PATH != 0
        && entry.namespace_node.is_none()
        && matches!(entry.kind, FdKind::Ipc(_))
    {
        let result = match super::fs::memory_file(&entry) {
            _ if entry.may_change().is_err() => SyscallResult::Err(EROFS as u64),
            Some(file) => in_memory(file.object(), change),
            None => match (DevNode::of(&entry), Credentials::current(false)) {
                (Some(node), Ok(cred)) => node.change(change, &cred),
                (None, _) => SyscallResult::Err(EOPNOTSUPP as u64),
                (_, Err(errno)) => SyscallResult::Err(errno),
            },
        };
        return crate::fs::notify::after(&entry, result, event(change));
    }
    crate::fs::notify::after(&entry, by_entry(&entry, change), event(change))
}

fn by_entry(entry: &FileDescriptor, change: Change) -> SyscallResult {
    let cred = match Credentials::current(false) {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // A terminal revoked from this description changes through it no more.
    if entry.terminal_revoked() {
        return SyscallResult::Err(EIO as u64);
    }
    if let Err(errno) = entry.may_change() {
        return SyscallResult::Err(errno);
    }
    if let Some(handle) = &entry.namespace_node {
        return match vfs::names::held(handle) {
            Ok((fs, node)) => update(fs.as_ref(), &node, change, &cred),
            Err(error) => SyscallResult::Err(error.into()),
        };
    }
    match &entry.kind {
        FdKind::PipeRead(pipe) | FdKind::PipeWrite(pipe) => match pipe.lock().change(change, &cred) {
            Ok(()) => SyscallResult::Ok(0),
            Err(error) => SyscallResult::Err(error.into()),
        },
        FdKind::PtySlave(_) | FdKind::Device(_) | FdKind::StdIo(_) => match DevNode::of(entry) {
            Some(node) => node.change(change, &cred),
            None => SyscallResult::Err(EOPNOTSUPP as u64),
        },
        FdKind::Ipc(object) => match DevNode::of(entry) {
            Some(node) => node.change(change, &cred),
            None => object.change(change, &cred).map_or_else(SyscallResult::Err, |()| SyscallResult::Ok(0)),
        },
        FdKind::RegularFile(file) => {
            update(file.open.fs.as_ref(), &file.open.node, change, &cred)
        }
        FdKind::Directory(dir) => {
            let dir = dir.lock();
            let (fs, node) = (dir.open.fs.clone(), dir.open.node.clone());
            drop(dir);
            update(fs.as_ref(), &node, change, &cred)
        }
        FdKind::FifoRead(_, _, entry) | FdKind::FifoWrite(_, _, entry) | FdKind::FifoReadWrite(_, _, entry) => {
            match fifo(entry) {
                Ok((fs, node)) => update(fs.as_ref(), &node, change, &cred),
                Err(errno) => SyscallResult::Err(errno),
            }
        }
        _ => SyscallResult::Err(EOPNOTSUPP as u64),
    }
}

pub fn sys_chmod(path: u64, mode: u32) -> SyscallResult {
    pathname(AT_FDCWD, path, true, false, Change::Mode(mode))
}
pub fn sys_fchmod(fd: i32, mode: u32) -> SyscallResult {
    by_fd(fd, Change::Mode(mode))
}
pub fn sys_fchmodat(fd: i32, path: u64, mode: u32) -> SyscallResult {
    pathname(fd, path, true, false, Change::Mode(mode))
}
pub fn sys_fchmodat2(fd: i32, path: u64, mode: u32, flags: u32) -> SyscallResult {
    pathname_at(fd, path, flags, Change::Mode(mode))
}
/// `call` with the change that a caller asks for by the IDs of its user namespace, -1
/// being none: EINVAL for one that has no user or group there.
fn owned_by(uid: u32, gid: u32, call: impl FnOnce(Change) -> SyscallResult) -> SyscallResult {
    let own = crate::process::namespaces::user_ns();
    match own.change_user(uid).and_then(|uid| Ok(Change::Owner(uid, own.change_group(gid)?))) {
        Ok(change) => call(change),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

pub fn sys_chown(path: u64, uid: u32, gid: u32) -> SyscallResult {
    owned_by(uid, gid, |change| pathname(AT_FDCWD, path, true, false, change))
}
pub fn sys_lchown(path: u64, uid: u32, gid: u32) -> SyscallResult {
    owned_by(uid, gid, |change| pathname(AT_FDCWD, path, false, false, change))
}
pub fn sys_fchown(fd: i32, uid: u32, gid: u32) -> SyscallResult {
    owned_by(uid, gid, |change| by_fd(fd, change))
}
pub fn sys_fchownat(fd: i32, path: u64, uid: u32, gid: u32, flags: u32) -> SyscallResult {
    owned_by(uid, gid, |change| pathname_at(fd, path, flags, change))
}

fn pathname_at(fd: i32, path: u64, flags: u32, change: Change) -> SyscallResult {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    pathname(fd, path, flags & AT_SYMLINK_NOFOLLOW == 0, flags & AT_EMPTY_PATH != 0, change)
}
