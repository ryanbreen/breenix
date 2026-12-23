//! Namespace files and setns(2) (K48 phase a, `docs/users/namespaces.md`).
//! Following a link in `/proc/<pid>/ns` gives a `NamespaceFile`, which
//! ioctl_ns(2) describes and setns(2) joins. The only namespaces are the
//! initial ones (`process::namespace`), so a join leaves the caller where it
//! is, except that joining the mount namespace makes `/` its root and
//! working directory, as Linux does.

use super::errno::{EINVAL, ENOMEM, EPERM, ESRCH};
use super::held_open::PathOnly;
use super::namespace_rules::{self as rules, Answer, Caller};
use super::pidfd::PidFd;
use super::SyscallResult;
use crate::fs::namei::WorkingDir;
use crate::fs::permissions::Credentials;
use crate::ipc::fd::status_flags::{O_CLOEXEC, O_RDONLY};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::object::IpcFile;
use crate::process::namespace::Kind;
use crate::process::privilege::{self, Operation};
use crate::syscall::fs::{Stat, S_IFREG};
use alloc::sync::Arc;

/// statfs(2)'s NSFS_MAGIC.
pub const NSFS_MAGIC: u64 = 0x6e73_6673;
/// st_dev of a namespace file, distinct from procfs's own.
const DEVICE: u64 = 0xffff_0009;

/// An open namespace.
#[derive(Debug)]
pub struct NamespaceFile(Kind);

impl NamespaceFile {
    /// A new descriptor for the namespace, with open(2)'s `flags`.
    pub(crate) fn opened(kind: Kind, flags: u32) -> Result<FileDescriptor, u64> {
        let file = Arc::try_new(Self(kind)).map_err(|_| ENOMEM as u64)?;
        FileDescriptor::try_opened(FdKind::Ipc(file), flags)
    }

    /// The namespace a descriptor names, directly or as an O_PATH handle.
    pub(crate) fn of(kind: &FdKind) -> Option<Kind> {
        let kind = PathOnly::held(kind).map_or(kind, |held| &held.kind);
        let FdKind::Ipc(object) = kind else { return None };
        object.as_any().downcast_ref::<Self>().map(|file| file.0)
    }

    pub(crate) fn ioctl(&self, request: u64, arg: u64) -> Result<u64, u64> {
        // An ioctl(2) request is an unsigned int.
        match rules::ioctl(self.0, request as u32).map_err(|errno| errno as u64)? {
            Answer::Type(flag) => Ok(u64::from(flag)),
            Answer::OwnerUid => super::userptr::copy_to_user(arg as *mut u32, &0).map(|()| 0),
            Answer::Open(kind) => {
                let entry = Self::opened(kind, O_RDONLY | O_CLOEXEC)?;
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

impl IpcFile for NamespaceFile {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    /// Two processes are in one namespace when st_dev and st_ino agree.
    fn fill_stat(&self, st: &mut Stat) {
        st.st_dev = DEVICE;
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

fn setns(fd: i32, nstype: u32) -> Result<(), u64> {
    let entry = super::metadata::io_entry(fd)?;
    let FdKind::Ipc(object) = &entry.kind else {
        return Err(EINVAL as u64);
    };
    let kinds = if let Some(file) = object.as_any().downcast_ref::<NamespaceFile>() {
        rules::one(file.0, nstype)
    } else if let Some(pidfd) = object.as_any().downcast_ref::<PidFd>() {
        let kinds = rules::several(nstype);
        if kinds.is_ok() {
            pidfd.may_read_namespaces()?;
        }
        kinds
    } else {
        Err(EINVAL)
    }
    .map_err(|errno| errno as u64)?;

    let privileged = match privilege::require(Operation::JoinNamespace) {
        Ok(()) => true,
        Err(errno) if errno == Operation::JoinNamespace.errno() => false,
        Err(errno) => return Err(errno),
    };
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    // The thread and CLONE_FS checks and the move are one step under
    // PROCESS_MANAGER, so no thread can begin to share the directories in
    // between. The privilege is the one the caller held just above.
    let left = crate::process::with_process_manager(|manager| -> Result<_, u64> {
        let (pid, process) = manager.find_process_by_thread(tid).ok_or(ESRCH as u64)?;
        let caller = Caller {
            privileged,
            threaded: manager.group_has_other_live_rows(pid),
            shares_fs: manager.shares_working_dir(pid),
        };
        rules::join(kinds, caller).map_err(|errno| errno as u64)?;
        Ok((kinds & Kind::Mnt.flag() != 0)
            .then(|| (process.cwd.replace(WorkingDir::Root), process.cwd.replace_root(WorkingDir::Root))))
    })
    .ok_or(ESRCH as u64)??;
    // Released after the process manager, as chdir releases its old directory.
    drop(left);
    Ok(())
}
