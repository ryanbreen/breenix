//! Namespace files, setns(2), unshare(2), and pivot_root(2) (K48,
//! `docs/users/namespaces.md`). Following a link in `/proc/<pid>/ns` gives a
//! `NamespaceFile`, which ioctl_ns(2) describes, setns(2) joins, and mount(2)
//! can bind onto a file. `process::namespaces` holds what a process is in.

use super::errno::{EINVAL, ENOMEM, EPERM, ESRCH, EUSERS};
use super::held_open::PathOnly;
use super::namespace_rules::{self as rules, Answer};
use super::pidfd::PidFd;
use super::SyscallResult;
use crate::fs::namei::HeldDir;
use crate::fs::permissions::Credentials;
use crate::fs::vfs::{mount::Pinned, mount_ops};
use crate::ipc::fd::status_flags::{O_CLOEXEC, O_RDONLY};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::object::IpcFile;
use crate::process::namespace::Kind;
use crate::process::namespaces::{self, Fresh, Namespace};
use crate::process::privilege::{self, Operation};
use crate::process::process::Process;
use crate::process::user_ns::Over;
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
            Answer::OwnerUid => {
                let Namespace::User(of) = &self.0 else { return Err(EINVAL as u64) };
                let owner = privilege::current_identity()?.user_ns.uid(of.owner().0);
                super::userptr::copy_to_user(arg as *mut u32, &owner).map(|()| 0)
            }
            Answer::Owner => {
                let owner = self.0.owner().ok_or(EPERM as u64)?;
                if !owner.is_within(&privilege::current_identity()?.user_ns) {
                    return Err(EPERM as u64);
                }
                Self::install(Namespace::User(owner))
            }
            Answer::Parent => {
                let parent = match &self.0 {
                    Namespace::User(of) => {
                        let own = privilege::current_identity()?.user_ns;
                        of.parent().filter(|parent| parent.is_within(&own)).cloned().map(Namespace::User)
                    }
                    Namespace::Pid(of) => {
                        let own = crate::task::thread::current_pid_ns();
                        of.parent().filter(|parent| parent.is_within(&own)).cloned().map(Namespace::Pid)
                    }
                    _ => None,
                };
                Self::install(parent.ok_or(EPERM as u64)?)
            }
            Answer::Number { there, group } => {
                let Namespace::Pid(other) = &self.0 else { return Err(EINVAL as u64) };
                let own = crate::task::thread::current_pid_ns();
                let (from, to) = if there { (&own, other) } else { (other, &own) };
                let number = u64::try_from(arg as i32).map_err(|_| ESRCH as u64)?;
                let named = from.find(number).ok_or(ESRCH as u64)?;
                let named = crate::process::with_process_manager(|manager| {
                    let row = manager.get_process(named).filter(|row| !row.is_terminated())?;
                    Some(if group { row.thread_group() } else { named })
                });
                named.flatten().and_then(|named| to.shows(named)).ok_or(ESRCH as u64)
            }
        }
    }

    /// A close-on-exec, read-only descriptor of the caller's for `namespace`.
    fn install(namespace: Namespace) -> Result<u64, u64> {
        let entry = Self::opened(namespace, O_RDONLY | O_CLOEXEC)?;
        let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
        crate::process::with_process_manager(|manager| {
            let (_, process) = manager.find_process_by_thread_mut(tid).ok_or(ESRCH as u64)?;
            process.fd_table.alloc_with_entry(entry).map(|fd| fd as u64).map_err(|errno| errno as u64)
        })
        .ok_or(ESRCH as u64)?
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

    fn change(&self, _change: crate::fs::vfs::attributes::AttributeChange, _cred: &Credentials) -> Result<(), u64> {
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

/// The namespaces that a setns joins, in the place of their kind.
pub(crate) type Joined = [Option<Namespace>; Kind::ALL.len()];

/// The calling thread's row.
fn row(manager: &mut ProcessManager, tid: u64) -> Result<(ProcessId, &mut Process), u64> {
    manager.find_process_by_thread_mut(tid).ok_or(ESRCH as u64)
}

fn setns(fd: i32, nstype: u32) -> Result<(), u64> {
    let entry = super::metadata::io_entry(fd)?;
    let FdKind::Ipc(object) = &entry.kind else {
        return Err(EINVAL as u64);
    };
    // Each namespace is held before the first is joined, so the call joins
    // them all or none.
    let (kinds, joined) = if let Some(file) = object.as_any().downcast_ref::<NamespaceFile>() {
        let kinds = rules::one(file.0.kind(), nstype).map_err(|errno| errno as u64)?;
        let mut joined = Joined::default();
        joined[file.0.kind().slot()] = Some(file.0.clone());
        (kinds, joined)
    } else if let Some(pidfd) = object.as_any().downcast_ref::<PidFd>() {
        let kinds = rules::several(nstype).map_err(|errno| errno as u64)?;
        (kinds, pidfd.namespaces(kinds)?)
    } else {
        return Err(EINVAL as u64);
    };
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    if kinds & Kind::Ipc.flag() != 0 {
        // The SEM_UNDO list belongs to the namespace the caller leaves.
        crate::process::with_process_manager(|manager| may_join(manager, tid, &joined)).ok_or(ESRCH as u64)??;
        crate::ipc::sysv::leave_undo()?;
    }
    // The checks and the move are one step under PROCESS_MANAGER, so no thread
    // can begin to share the directories in between.
    let left = crate::process::with_process_manager(|manager| -> Result<_, u64> {
        may_join(manager, tid, &joined)?;
        let (_, process) = row(manager, tid)?;
        let left = (process.namespaces.clone(), process.cred.user_ns.clone());
        for namespace in joined.iter().flatten() {
            process.join(namespace);
        }
        let dirs = (kinds & Kind::Mnt.flag() != 0)
            .then(|| (process.cwd.replace(HeldDir::default()), process.cwd.replace_root(HeldDir::default())));
        Ok((left, dirs))
    })
    .ok_or(ESRCH as u64)??;
    // Released after the process manager, as chdir releases its old directory.
    drop(left);
    namespaces::kick();
    Ok(())
}

/// Whether the calling thread may join each of `joined`, in the order that
/// setns takes them, with what capabilities a user namespace among them gives.
fn may_join(manager: &mut ProcessManager, tid: u64, joined: &Joined) -> Result<(), u64> {
    let (pid, _) = row(manager, tid)?;
    let threaded = manager.group_has_other_live_rows(pid);
    let shares_fs = manager.shares_working_dir(pid);
    let (_, process) = row(manager, tid)?;
    let mut cred = process.cred.clone();
    for namespace in rules::ORDER.iter().filter_map(|kind| joined[kind.slot()].as_ref()) {
        // "CAP_SYS_ADMIN both in its own user namespace and in the user namespace that
        // owns the target": for a user namespace, in that one.
        let owner = match namespace {
            Namespace::User(to) => to.clone(),
            other => other.owner().unwrap_or_default(),
        };
        let admin = Operation::JoinNamespace.capability();
        let may = cred.has(admin, Over::Owner(&owner));
        match namespace {
            // "To reenter its current user namespace" is refused to anyone.
            Namespace::User(to) if *to == cred.user_ns || threaded || shares_fs => return Err(EINVAL as u64),
            Namespace::Initial(Kind::Time) if threaded => return Err(EUSERS as u64),
            _ if !may => return Err(EPERM as u64),
            Namespace::User(to) => cred.enter(to.clone()),
            _ if !cred.has(admin, Over::Own) => return Err(EPERM as u64),
            Namespace::Mnt(_) | Namespace::Initial(Kind::Mnt) => {
                if !cred.has(Operation::Chroot.capability(), Over::Own) {
                    return Err(EPERM as u64);
                }
                if shares_fs {
                    return Err(EINVAL as u64);
                }
            }
            // "One's own PID namespace, or a descendant".
            Namespace::Pid(to) if !to.is_within(&process.pid_ns) => return Err(EINVAL as u64),
            _ => {}
        }
    }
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
        let left = (process.namespaces.clone(), process.cred.user_ns.clone());
        let cwd = cwd.map(|cwd| core::mem::replace(&mut process.cwd, cwd));
        let fds = fds.map(|fds| core::mem::replace(&mut process.fd_table, fds));
        process.enter(&fresh);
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
