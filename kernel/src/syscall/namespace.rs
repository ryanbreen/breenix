//! Namespace files, setns(2), unshare(2), and pivot_root(2) (K48,
//! `docs/users/namespaces.md`). Following a link in `/proc/<pid>/ns` gives a
//! `NamespaceFile`, which ioctl_ns(2) describes, setns(2) joins, and mount(2)
//! can bind onto a file. `process::namespaces` holds what a process is in.

use super::errno::{EINVAL, ENOMEM, EPERM, ESRCH};
use super::held_open::PathOnly;
use super::namespace_rules::{self as rules, Answer, Caller};
use super::pidfd::PidFd;
use super::SyscallResult;
use crate::fs::namei::WorkingDir;
use crate::fs::permissions::Credentials;
use crate::fs::vfs::{mount::Pinned, mount_ops};
use crate::ipc::fd::status_flags::{O_CLOEXEC, O_RDONLY};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::object::IpcFile;
use crate::process::namespace::Kind;
use crate::process::namespaces::{self, Fresh, Namespace, Namespaces};
use crate::process::privilege::{self, Operation};
use crate::process::process::Process;
use crate::process::{ProcessId, ProcessManager};
use crate::syscall::fs::{Stat, S_IFREG};
use alloc::sync::Arc;
use alloc::vec::Vec;

/// statfs(2)'s NSFS_MAGIC.
pub const NSFS_MAGIC: u64 = 0x6e73_6673;
/// An open namespace, or one a bind mount shows. It keeps the namespace.
#[derive(Debug)]
pub struct NamespaceFile(pub(crate) Namespace);

impl NamespaceFile {
    /// st_dev of a namespace file, distinct from procfs's own.
    pub const DEVICE: u64 = 0xffff_0009;

    /// A new descriptor for the namespace, with open(2)'s `flags`.
    pub(crate) fn opened(namespace: Namespace, flags: u32) -> Result<FileDescriptor, u64> {
        let file = Arc::try_new(Self(namespace)).map_err(|_| ENOMEM as u64)?;
        FileDescriptor::try_opened(FdKind::Ipc(file), flags)
    }

    /// The namespace a descriptor names, directly or as an O_PATH handle.
    pub(crate) fn of(kind: &FdKind) -> Option<&Namespace> {
        let kind = PathOnly::held(kind).map_or(kind, |held| &held.kind);
        let FdKind::Ipc(object) = kind else { return None };
        object.as_any().downcast_ref::<Self>().map(|file| &file.0)
    }

    /// The same namespace, for a bind mount to hold. None for a descriptor of
    /// anything else.
    pub(crate) fn pinned(kind: &FdKind) -> Option<Result<Arc<dyn Pinned>, u64>> {
        let file = Self(Self::of(kind)?.clone());
        Some(match Arc::try_new(file) {
            Ok(file) => Ok(file),
            Err(_) => Err(ENOMEM as u64),
        })
    }

    pub(crate) fn ioctl(&self, request: u64, arg: u64) -> Result<u64, u64> {
        // An ioctl(2) request is an unsigned int.
        match rules::ioctl(self.0.kind(), request as u32).map_err(|errno| errno as u64)? {
            Answer::Type(flag) => Ok(u64::from(flag)),
            Answer::OwnerUid => super::userptr::copy_to_user(arg as *mut u32, &0).map(|()| 0),
            Answer::Open(kind) => {
                let entry = Self::opened(Namespace::Initial(kind), O_RDONLY | O_CLOEXEC)?;
                let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
                crate::process::with_process_manager(|manager| {
                    let (_, process) = manager.find_process_by_thread_mut(tid).ok_or(ESRCH as u64)?;
                    process.fd_table.alloc_with_entry(entry).map(|fd| fd as u64).map_err(|errno| errno as u64)
                })
                .ok_or(ESRCH as u64)?
            }
        }
    }
}

impl Pinned for NamespaceFile {
    fn label(&self) -> Result<Vec<u8>, u64> {
        let text = crate::task::fallible::try_format(format_args!("{:?}", self.0)).map_err(|_| ENOMEM as u64)?;
        Ok(text.into_bytes())
    }

    fn space(&self) -> Option<usize> {
        self.0.space()
    }

    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

impl IpcFile for NamespaceFile {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    /// Two processes are in one namespace when st_dev and st_ino agree.
    fn fill_stat(&self, st: &mut Stat) {
        st.st_dev = Self::DEVICE;
        st.st_ino = self.0.inode();
        st.st_mode = S_IFREG | 0o444;
        st.st_nlink = 1;
    }

    fn statfs_magic(&self) -> u64 {
        NSFS_MAGIC
    }

    /// Ready for reading and writing, as a regular file is (poll(2)).
    fn poll_events(&self) -> i16 {
        crate::ipc::poll::events::POLLIN | crate::ipc::poll::events::POLLOUT
    }

    fn changes(&self) -> Option<(u64, u64)> {
        Some((0, 0))
    }

    fn chmod(&self, _mode: u32, _cred: &Credentials) -> Result<(), u64> {
        Err(EPERM as u64)
    }

    fn chown(&self, _uid: u32, _gid: u32, _cred: &Credentials) -> Result<(), u64> {
        Err(EPERM as u64)
    }
}

/// setns(fd, nstype): join the namespace `fd` names, or with a pidfd those
/// of its process that `nstype` lists.
pub fn sys_setns(fd: i32, nstype: u32) -> SyscallResult {
    match setns(fd, nstype) {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// What setns joins, held.
enum To {
    One(Namespace),
    /// Those of a process.
    Process(Namespaces),
}

impl To {
    /// Its namespace of `kind`: ESRCH when the process has ended since.
    fn get(&self, kind: Kind) -> Result<Namespace, u64> {
        match self {
            To::One(namespace) => Ok(namespace.clone()),
            To::Process(theirs) => theirs.get(kind).map_err(|_| ESRCH as u64),
        }
    }
}

/// The calling thread's row.
fn row(manager: &mut ProcessManager, tid: u64) -> Result<(ProcessId, &mut Process), u64> {
    manager.find_process_by_thread_mut(tid).ok_or(ESRCH as u64)
}

fn setns(fd: i32, nstype: u32) -> Result<(), u64> {
    let entry = super::metadata::io_entry(fd)?;
    let FdKind::Ipc(object) = &entry.kind else {
        return Err(EINVAL as u64);
    };
    let (kinds, to) = if let Some(file) = object.as_any().downcast_ref::<NamespaceFile>() {
        let kinds = rules::one(file.0.kind(), nstype).map_err(|errno| errno as u64)?;
        (kinds, To::One(file.0.clone()))
    } else if let Some(pidfd) = object.as_any().downcast_ref::<PidFd>() {
        let kinds = rules::several(nstype).map_err(|errno| errno as u64)?;
        (kinds, To::Process(pidfd.namespaces()?))
    } else {
        return Err(EINVAL as u64);
    };

    // setns(2): a mount namespace needs CAP_SYS_CHROOT too.
    let privilege = privilege::require(Operation::JoinNamespace).and_then(|()| {
        if kinds & Kind::Mnt.flag() != 0 { privilege::require(Operation::Chroot) } else { Ok(()) }
    });
    let privileged = match privilege {
        Ok(()) => true,
        Err(errno) if errno == Operation::JoinNamespace.errno() => false,
        Err(errno) => return Err(errno),
    };
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let check = |manager: &mut ProcessManager| -> Result<(), u64> {
        let (pid, _) = row(manager, tid)?;
        let caller = Caller {
            privileged,
            threaded: manager.group_has_other_live_rows(pid),
            shares_fs: manager.shares_working_dir(pid),
        };
        rules::join(kinds, caller).map_err(|errno| errno as u64)
    };
    // Each namespace is held before the first is joined, so the call joins
    // them all or none.
    let mut joined: [Option<Namespace>; Kind::ALL.len()] = Default::default();
    for (slot, kind) in joined.iter_mut().zip(Kind::ALL) {
        if kinds & kind.flag() != 0 {
            *slot = Some(to.get(kind)?);
        }
    }
    if kinds & Kind::Ipc.flag() != 0 {
        // The SEM_UNDO list belongs to the namespace the caller leaves.
        crate::process::with_process_manager(check).ok_or(ESRCH as u64)??;
        crate::ipc::sysv::leave_undo()?;
    }
    // The thread and CLONE_FS checks and the move are one step under
    // PROCESS_MANAGER, so no thread can begin to share the directories in
    // between. The privilege is the one the caller held just above.
    let left = crate::process::with_process_manager(|manager| -> Result<_, u64> {
        check(manager)?;
        let (_, process) = row(manager, tid)?;
        let left = process.namespaces.clone();
        for namespace in joined.iter().flatten() {
            process.namespaces.join(namespace);
        }
        let dirs = (kinds & Kind::Mnt.flag() != 0)
            .then(|| (process.cwd.replace(WorkingDir::Root), process.cwd.replace_root(WorkingDir::Root)));
        Ok((left, dirs))
    })
    .ok_or(ESRCH as u64)??;
    // Released after the process manager, as chdir releases its old directory.
    drop(left);
    namespaces::kick();
    Ok(())
}

/// unshare(flags): give the calling thread its own of what it shares, and new
/// namespaces, copied from those it is in.
pub fn sys_unshare(flags: u64) -> SyscallResult {
    match unshare(flags) {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn unshare(flags: u64) -> Result<(), u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let threaded = crate::process::with_process_manager(|manager| {
        row(manager, tid).map(|(pid, _)| pid).map(|pid| manager.group_has_other_live_rows(pid))
    })
    .ok_or(ESRCH as u64)??;
    let own = rules::unshare(flags, threaded).map_err(|errno| errno as u64)?;
    // Everything that can be refused comes before the first change, and the
    // mount table is not touched under PROCESS_MANAGER.
    let fresh = Fresh::create(own.kinds)?;
    let (cwd, fds) = crate::process::with_process_manager(|manager| -> Result<_, u64> {
        let (_, process) = row(manager, tid)?;
        let cwd = if own.fs { Some(process.cwd.try_copy().map_err(|_| ENOMEM as u64)?) } else { None };
        // A table no one shares stays: closing its copy would end what the
        // process holds through it.
        let fds = if own.files && process.fd_table.is_shared() {
            Some(process.fd_table.prepare_copy(false).map_err(|errno| errno as u64)?.publish())
        } else {
            None
        };
        Ok((cwd, fds))
    })
    .ok_or(ESRCH as u64)??;
    if own.undo {
        crate::ipc::sysv::leave_undo()?;
    }
    let left = crate::process::with_process_manager(|manager| -> Result<_, u64> {
        let (_, process) = row(manager, tid)?;
        let left = process.namespaces.clone();
        let cwd = cwd.map(|cwd| core::mem::replace(&mut process.cwd, cwd));
        let fds = fds.map(|fds| core::mem::replace(&mut process.fd_table, fds));
        process.namespaces.enter(&fresh, &process.cwd);
        Ok((left, cwd, fds))
    })
    .ok_or(ESRCH as u64)??;
    // Released after the process manager.
    drop(left);
    namespaces::kick();
    Ok(())
}

/// pivot_root(new_root, put_old): make the mount `new_root` the root of the
/// caller's mount namespace, with the old one at `put_old`.
pub fn sys_pivot_root(new_root: u64, put_old: u64) -> SyscallResult {
    let pivot = || {
        let cred = Credentials::current(false)?;
        if !privilege::allowed(&cred, Operation::PivotRoot) {
            return Err(Operation::PivotRoot.errno());
        }
        mount_ops::pivot_root(new_root, put_old, &cred)
    };
    match pivot() {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}
