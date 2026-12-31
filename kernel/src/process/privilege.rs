//! The operations only a privileged process may perform, in one list, and the
//! rule for inspecting another process (`docs/users/design.md`, section 2).
//!
//! Privilege is a capability in the caller's effective set, one for each operation
//! (`Operation::capability`, capabilities(7)), over the user namespace that owns what
//! the operation changes (`Operation::owner`, `process::user_ns`). The checks for these
//! operations name their `Operation` (through `require`, `allowed` or its refusal
//! errno), so this list is the audit of what takes a capability. Checks that belong to a
//! file's or an object's own permission bits (open, unlink, chmod, kill, IPC
//! modes) are not here: they follow `fs::permissions::Credentials::may` and
//! the rules beside each object, which ask for their own capability. The display's
//! diagnostic pixel read-back, in `syscall/graphics.rs`, is not here either, since it
//! also requires the caller to own the display.

use super::capability as cap;
use crate::fs::permissions::Credentials;
use crate::process::user_ns::{Over, UserNs};
use crate::syscall::errno::{EACCES, EPERM};

/// An operation that takes a capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    /// Change the host name or NIS domain via a syscall or /proc/sys.
    SetHostName,
    /// Final system reset or power-off, coordinated by PID 1.
    Reboot,
    /// chroot.
    Chroot,
    /// Raising a hard resource limit (setrlimit, prlimit).
    RaiseHardLimit,
    /// Binding a TCP or UDP port below 1024.
    LowPort,
    /// Changing an interface, a route, or the ARP cache (netdevice(7), arp(7)),
    /// asking for a DHCP release or renewal, or giving a socket SO_DEBUG, SO_MARK,
    /// a high SO_PRIORITY (socket(7)), or IP_TRANSPARENT (ip(7)).
    NetAdmin,
    /// Opening a raw or a packet socket, which sends any message of its protocol
    /// and sees those this host receives (raw(7), packet(7)), or giving a
    /// socket IP options that an ordinary user may not send, or IP_TRANSPARENT
    /// (ip(7)).
    RawSocket,
    /// Changing which interface a socket uses (socket(7) SO_BINDTODEVICE).
    BindToDevice,
    /// Creating a character or block device node (mknod).
    DeviceNode,
    /// Reading the kernel's retained output: `/proc/kmsg` and the console's
    /// retained text.
    KernelLog,
    /// Reading or controlling the tracing framework (`/proc/trace`).
    Trace,
    /// Revoking the controlling terminal from the descriptions open on it
    /// (vhangup), which getty does before each login.
    TerminalHangup,
    /// Taking a terminal from the session that has it, or through a descriptor
    /// not open for reading (ioctl_tty(2) TIOCSCTTY).
    TakeTerminal,
    /// Claiming the last report slot of `/proc/breenix/frames` or
    /// `/proc/breenix/kmem`. Anyone may read them; an unprivileged open is
    /// EBUSY rather than refused when the other slots are held.
    ReportSlot,
    /// Giving a pipe a capacity above pipe-max-size (fcntl(2) F_SETPIPE_SZ,
    /// pipe(7)), and changing the limits on the pages of a user's pipes.
    PipeSize,
    /// Lowering a process's oom_score_adj below the floor the last privileged
    /// write set (proc_pid_oom_score_adj(5)). Refused with EACCES, as a
    /// `/proc` file.
    OomScoreFloor,
    /// Turning process accounting on or off (acct(2)).
    Accounting,
    /// Joining a namespace (setns(2)).
    JoinNamespace,
    /// Making a namespace (unshare(2), clone(2)).
    NewNamespace,
    /// Choosing the number of a new process or thread (clone(2), set_tid).
    ChooseNumber,
    /// Changing the root mount of a mount namespace (pivot_root(2)).
    PivotRoot,
    /// Mounting, moving, changing, and unmounting in the caller's mount namespace
    /// (mount(2), umount2(2)).
    Mount,
    /// Turning swap on or off (swapon(2)).
    Swap,
    /// Setting a login-session tag, or signalling the processes that hold
    /// one (`docs/users/login.md`).
    LoginTag,
    /// Installing a seccomp filter without no_new_privs (seccomp(2)).
    SeccompFilter,
    /// Setting the system's or the hardware clock, and the hardware clock's alarm.
    Clock,
    /// Asking for a file's disk blocks (FIBMAP).
    BlockMap,
    /// Administering what has no capability of its own: a file system, a disk, a
    /// loop device, the seat, the windows of others, and the test controls.
    Administer,
}

/// Whose the object of an operation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    /// The first user namespace: the operation reaches what no namespace divides.
    First,
    /// The caller's own user namespace: the operation reaches the caller alone.
    Caller,
    /// The user namespace that owns the caller's mount namespace.
    Mounts,
    /// One that only the place of the check knows, and passes to `require_over`.
    /// Asked for without it, the operation is the first namespace's.
    Named,
}

impl Operation {
    /// The user namespace that owns what the operation changes. A new operation is
    /// the first namespace's until something says that it is not.
    fn owner(self) -> Owner {
        match self {
            // It changes what the caller's own names mean, or what it may call.
            Operation::Chroot | Operation::SeccompFilter | Operation::NewNamespace => Owner::Caller,
            Operation::PivotRoot | Operation::Mount => Owner::Mounts,
            // The UTS namespace, the PID namespace, and the namespace to join.
            Operation::SetHostName | Operation::ChooseNumber | Operation::JoinNamespace => Owner::Named,
            Operation::Reboot
            | Operation::RaiseHardLimit
            | Operation::LowPort
            | Operation::NetAdmin
            | Operation::RawSocket
            | Operation::BindToDevice
            | Operation::DeviceNode
            | Operation::KernelLog
            | Operation::Trace
            | Operation::TerminalHangup
            | Operation::TakeTerminal
            | Operation::ReportSlot
            | Operation::PipeSize
            | Operation::OomScoreFloor
            | Operation::Accounting
            | Operation::Swap
            | Operation::LoginTag
            | Operation::Clock
            | Operation::BlockMap
            | Operation::Administer => Owner::First,
        }
    }

    /// The capability that capabilities(7) gives the operation. For one that only
    /// Breenix has, it is the one that covers its nearest relative there.
    pub fn capability(self) -> u32 {
        match self {
            Operation::Reboot => cap::SYS_BOOT,
            Operation::Chroot => cap::SYS_CHROOT,
            Operation::RaiseHardLimit | Operation::PipeSize | Operation::OomScoreFloor | Operation::ReportSlot => {
                cap::SYS_RESOURCE
            }
            Operation::LowPort => cap::NET_BIND_SERVICE,
            Operation::NetAdmin => cap::NET_ADMIN,
            // socket(7) gives SO_BINDTODEVICE to CAP_NET_RAW.
            Operation::RawSocket | Operation::BindToDevice => cap::NET_RAW,
            Operation::DeviceNode => cap::MKNOD,
            Operation::KernelLog => cap::SYSLOG,
            Operation::TerminalHangup => cap::SYS_TTY_CONFIG,
            Operation::Accounting => cap::SYS_PACCT,
            Operation::Clock => cap::SYS_TIME,
            Operation::BlockMap => cap::SYS_RAWIO,
            Operation::SetHostName
            | Operation::Trace
            | Operation::TakeTerminal
            | Operation::JoinNamespace
            | Operation::NewNamespace
            | Operation::ChooseNumber
            | Operation::PivotRoot
            | Operation::Mount
            | Operation::Swap
            | Operation::LoginTag
            | Operation::SeccompFilter
            | Operation::Administer => cap::SYS_ADMIN,
        }
    }

    /// The refusal: EACCES for a port, a file under `/proc`, or a filter
    /// (seccomp(2)), EPERM otherwise.
    pub fn errno(self) -> u64 {
        match self {
            Operation::LowPort
            | Operation::KernelLog
            | Operation::Trace
            | Operation::OomScoreFloor
            | Operation::SeccompFilter => EACCES as u64,
            _ => EPERM as u64,
        }
    }
}

/// Whether credentials `cred` may perform `operation`.
pub fn allowed(cred: &Credentials, operation: Operation) -> bool {
    let owner;
    let over = match operation.owner() {
        Owner::Caller => Over::Own,
        Owner::Mounts => {
            owner = super::namespaces::space_owner();
            Over::Owner(&owner)
        }
        Owner::First | Owner::Named => Over::First,
    };
    cred.has(operation.capability(), over)
}

/// Refuse `operation` unless the caller has its capability. A kernel thread acts
/// with kernel credentials; a user thread without a process is refused.
pub fn require(operation: Operation) -> Result<(), u64> {
    require_if(operation, |cred| allowed(cred, operation))
}

/// `require`, for an operation on something that the user namespace `owner` owns.
pub fn require_over(operation: Operation, owner: &UserNs) -> Result<(), u64> {
    require_if(operation, |cred| cred.has(operation.capability(), Over::Owner(owner)))
}

fn require_if(operation: Operation, may: impl FnOnce(&Credentials) -> bool) -> Result<(), u64> {
    match Credentials::current(false) {
        Ok(cred) if may(&cred) => {
            note_privilege_used();
            Ok(())
        }
        Ok(_) => Err(operation.errno()),
        Err(errno) => Err(errno),
    }
}

/// acct(5) ASU: the calling process used its privilege. A kernel thread has
/// no process to mark.
fn note_privilege_used() {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return;
    };
    let guard = super::manager();
    if let Some((_, process)) = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid)) {
        process.cpu.note_privilege();
    }
}

/// Whether the calling thread may look into process `pid`'s private state, such
/// as `/proc/<pid>/exe`, `environ`, and `fd`: `ProcessManager::may_access`,
/// whose answer holds as long as the caller holds `manager`. A kernel thread
/// may.
pub fn may_look(manager: &super::ProcessManager, pid: super::ProcessId) -> bool {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return true;
    };
    match manager.find_process_by_thread(tid) {
        Some((caller, _)) => manager.may_access(caller, pid, super::ptrace::Access::Look),
        None => !crate::task::scheduler::thread_is_user(tid),
    }
}

/// The calling process's credentials: root's for a kernel thread, or for boot
/// code before its thread is registered; ESRCH for a user thread without a
/// process.
pub fn current_identity() -> Result<super::credentials::ProcessCredentials, u64> {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return super::credentials::ProcessCredentials::try_root().map_err(|_| crate::syscall::errno::ENOMEM as u64);
    };
    {
        let guard = super::manager();
        if let Some((_, process)) = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid)) {
            return Ok(process.cred.clone());
        }
    }
    if crate::task::scheduler::thread_is_user(tid) {
        Err(crate::fs::permissions::NO_PROCESS)
    } else {
        super::credentials::ProcessCredentials::try_root().map_err(|_| crate::syscall::errno::ENOMEM as u64)
    }
}

/// Refuse unless the caller may inspect process `pid` (`may_look`): ENOENT
/// when it does not exist or has exited, EACCES when the caller may not.
pub fn require_inspect(pid: u64) -> Result<(), u64> {
    const ENOENT: u64 = crate::syscall::errno::ENOENT as u64;
    let guard = super::manager();
    let manager = guard.as_ref().ok_or(ENOENT)?;
    let id = super::ProcessId::new(pid);
    manager.get_process(id).filter(|process| !process.is_terminated()).ok_or(ENOENT)?;
    if may_look(manager, id) { Ok(()) } else { Err(EACCES as u64) }
}
