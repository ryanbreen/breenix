//! Opening a held pipe, FIFO, terminal, device or proc file through
//! /proc/<pid>/fd/<n> (proc_pid_fd(5)).
//!
//! Being allowed to inspect the holder is not enough: the object's own owner
//! and mode decide, and an object with no owner to check is refused, O_PATH
//! included. `fs::reopen_held` opens regular files, directories and disks.
use crate::fs::attrs::InodeAttrs;
use crate::fs::devfs::DeviceType;
use crate::fs::permissions::Credentials;
use crate::ipc::fd::{add_reference, FdKind, FileDescriptor, ProcfsFile};
use crate::ipc::fd_flags::O_PATH;
use crate::syscall::errno::{EACCES, EIO, ENOMEM, ENXIO, EROFS};
use alloc::sync::Arc;
use core::sync::atomic::AtomicUsize;

const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_TRUNC: u32 = 0x200;

/// What an O_PATH open of a held object gives. I/O calls cannot reach the
/// object through it, and opening this handle through /proc/<pid>/fd makes
/// the object's own permission check again (open(2), O_PATH).
#[derive(Debug)]
pub(crate) struct PathOnly(FileDescriptor);

impl PathOnly {
    /// `fd` is a snapshot, so this counts as no reader, writer or terminal open.
    fn new(fd: FileDescriptor) -> Result<FdKind, u64> {
        let file = alloc::sync::Arc::try_new(Self(fd.detached()?)).map_err(|_| ENOMEM as u64)?;
        Ok(FdKind::Ipc(file))
    }

    pub(crate) fn held(kind: &FdKind) -> Option<&FileDescriptor> {
        let FdKind::Ipc(object) = kind else { return None };
        object.as_any().downcast_ref::<Self>().map(|file| &file.0)
    }
}

impl crate::ipc::object::IpcFile for PathOnly {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    // fstat describes the held object instead (`fs::descriptor_stat`).
    fn fill_stat(&self, _: &mut crate::syscall::fs::Stat) {}
}

/// Unlike the by-name check this has no O_PATH exemption: `open` returns a
/// `PathOnly` for that mode before it gets here.
fn check(attrs: InodeAttrs, flags: u32, cred: &Credentials) -> Result<(), u64> {
    check_acl(attrs, None, flags, cred)
}

/// `check` for the inode `node` names, with its access ACL (acl(5)).
fn check_node(node: &crate::fs::vfs::VNode, flags: u32, cred: &Credentials) -> Result<(), u64> {
    let attrs = node.filesystem.getattr(node.ino)?.attrs;
    check_acl(attrs, crate::fs::vfs::acl::of_vnode(node, attrs, cred).as_ref(), flags, cred)
}

fn check_acl(
    attrs: InodeAttrs,
    acl: Option<&crate::fs::attrs::posix_acl::Acl>,
    flags: u32,
    cred: &Credentials,
) -> Result<(), u64> {
    let mut wanted = match flags & 3 {
        O_RDONLY => 0o4,
        O_WRONLY => 0o2,
        _ => 0o6,
    };
    if flags & O_TRUNC != 0 {
        wanted |= 0o2;
    }
    if cred.may_acl(attrs, acl, wanted) {
        Ok(())
    } else {
        Err(EACCES as u64)
    }
}

/// The O_PATH handle on the object `fd`, a snapshot, holds. A handle on a
/// handle would hide the object from fstat and from a later open.
pub(crate) fn path_only(mut fd: FileDescriptor, flags: u32) -> Result<FileDescriptor, u64> {
    if let Some(held) = PathOnly::held(&fd.kind) {
        fd = held.try_snapshot().map_err(|e| e as u64)?;
    }
    let node = fd.namespace_node.clone();
    let mount = fd.mount().map(|held| held.again());
    let mut entry = FileDescriptor::try_opened(PathOnly::new(fd)?, flags)?.on_mount(mount);
    entry.namespace_node = node;
    Ok(entry)
}

/// Open the object `fd`, a snapshot, holds. `may_read_terminal` is the
/// controlling-terminal rule an open of the device by name applies.
pub(crate) fn open(
    fd: FileDescriptor,
    flags: u32,
    cred: &Credentials,
    may_read_terminal: &dyn Fn(DeviceType) -> Result<bool, u64>,
) -> Result<FileDescriptor, u64> {
    let refused = Err(EACCES as u64);
    if fd.terminal_revoked() {
        return refused;
    }
    match &fd.kind {
        FdKind::PipeRead(_)
        | FdKind::PipeWrite(_)
        | FdKind::FifoRead(..)
        | FdKind::FifoWrite(..)
        | FdKind::FifoReadWrite(..)
        | FdKind::Device(_)
        | FdKind::StdIo(_)
        | FdKind::PtySlave(_)
        | FdKind::ProcfsFile(_) => {}
        FdKind::PtyMaster(_) => return refused,
        _ => return Err(ENXIO as u64), // Sockets and other objects without an owner.
    }
    if flags & O_PATH != 0 {
        return path_only(fd, flags);
    }
    let node = fd.namespace_node.clone();
    let mount = fd.mount().map(|held| held.again());
    match &fd.kind {
        FdKind::PipeRead(pipe) | FdKind::PipeWrite(pipe) => {
            let (mode, (uid, gid)) = {
                let pipe = pipe.lock();
                (pipe.mode, pipe.owner)
            };
            check(InodeAttrs::new(mode, uid, gid), flags, cred)?;
        }
        FdKind::FifoRead(_, _, fifo) | FdKind::FifoWrite(_, _, fifo) | FdKind::FifoReadWrite(_, _, fifo) => {
            // The FIFO's pathname may already name another inode.
            let held = crate::arch_without_interrupts(|| fifo.lock().handle.clone());
            let held = held.ok_or(EACCES as u64)?;
            check_node(&held, flags, cred)?;
        }
        FdKind::Device(device) => {
            if !device.is_writable() && flags & 3 != O_RDONLY {
                return refused;
            }
            check(device.attrs(), flags, cred)?;
            if flags & 3 != O_WRONLY && !may_read_terminal(*device)? {
                return refused;
            }
        }
        // The kernel's initial descriptors are the console.
        FdKind::StdIo(_) => check(DeviceType::Console.attrs(), flags, cred)?,
        FdKind::PtySlave(pair) => {
            if !pair.is_unlocked() || pair.master_closed() {
                return Err(EIO as u64);
            }
            let (uid, gid, mode) = pair.slave_owner();
            check(InodeAttrs::new(mode, uid, gid), flags, cred)?;
        }
        FdKind::ProcfsFile(file) => {
            if flags & (3 | O_TRUNC) != O_RDONLY && file.mode & 0o200 == 0 {
                return Err(EROFS as u64);
            }
            check(InodeAttrs::new(file.mode, file.owner.0, file.owner.1), flags, cred)?;
        }
        _ => return refused,
    }
    if let Some(node) = &node {
        check_node(node, flags, cred)?;
    }
    // A detached path does not pin a spare. Recheck the original stamp
    // under the same lock as VT_DISALLOCATE before counting the new open.
    let _guard = if matches!(fd.kind, FdKind::Device(DeviceType::Vt(_))) {
        let guard = crate::process::manager();
        if fd.terminal_revoked() { return refused; }
        Some(guard)
    } else { None };
    // The end opened is the one the caller asked and was checked for.
    let kind = match (fd.kind, flags & 3) {
        (FdKind::PipeRead(pipe) | FdKind::PipeWrite(pipe), O_RDONLY) => FdKind::PipeRead(pipe),
        (FdKind::PipeRead(pipe) | FdKind::PipeWrite(pipe), O_WRONLY) => FdKind::PipeWrite(pipe),
        // No descriptor kind holds both ends of a pipe.
        (FdKind::PipeRead(_) | FdKind::PipeWrite(_), _) => return refused,
        (
            FdKind::FifoRead(path, buffer, fifo)
            | FdKind::FifoWrite(path, buffer, fifo)
            | FdKind::FifoReadWrite(path, buffer, fifo),
            mode,
        ) => match mode {
            O_RDONLY => FdKind::FifoRead(path, buffer, fifo),
            O_WRONLY => FdKind::FifoWrite(path, buffer, fifo),
            _ => FdKind::FifoReadWrite(path, buffer, fifo),
        },
        // Rendered again for the opener, whose view may hold less than the
        // holder's.
        (FdKind::ProcfsFile(file), mode) => {
            let opened = ProcfsFile {
                source: file.source,
                inode: file.inode,
                mode: file.mode,
                owner: file.owner,
                content: crate::fs::procfs::open_entry(file.source, mode != O_WRONLY).map_err(|e| e.unsigned_abs() as u64)?,
                position: AtomicUsize::new(0),
                reading: crate::ipc::sleep_mutex::SleepMutex::new(()),
            };
            FdKind::ProcfsFile(Arc::try_new(opened).map_err(|_| ENOMEM as u64)?)
        }
        (kind, _) => kind,
    };
    let mut entry = FileDescriptor::try_opened(kind, flags)?.on_mount(mount);
    add_reference(&entry.kind);
    entry.namespace_node = node;
    Ok(entry)
}
