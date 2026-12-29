//! What ioctl_ns(2), setns(2), unshare(2), and clone(2) answer about
//! namespaces. Where the pages leave the order of two refusals open, it is the
//! order Linux 7.0 gave when asked (`docs/users/namespaces.md`).

use super::errno::{EINVAL, ENOTTY};
use crate::process::namespace::Kind;

/// ioctl_ns(2)'s requests (rust-lang libc crate).
const NS_GET_USERNS: u32 = 0xb701;
const NS_GET_PARENT: u32 = 0xb702;
const NS_GET_NSTYPE: u32 = 0xb703;
const NS_GET_OWNER_UID: u32 = 0xb704;
/// The four that translate a number between PID namespaces, _IOR of an int
/// (rust-lang libc crate).
const NS_GET_PID_FROM_PIDNS: u32 = 0x8004_b706;
const NS_GET_TGID_FROM_PIDNS: u32 = 0x8004_b707;
const NS_GET_PID_IN_PIDNS: u32 = 0x8004_b708;
const NS_GET_TGID_IN_PIDNS: u32 = 0x8004_b709;

/// The kinds a process can have a namespace of its own of. Each other kind has
/// the initial namespace alone, and its flag is EINVAL to unshare and clone, as
/// from a kernel built without it.
pub const KINDS: u32 =
    Kind::User.flag() | Kind::Pid.flag() | Kind::Mnt.flag() | Kind::Uts.flag() | Kind::Ipc.flag();

/// The flags of unshare(2) and clone(2) that are not kinds (rust-lang libc
/// crate).
const CLONE_VM: u32 = 0x0000_0100;
const CLONE_FS: u32 = 0x0000_0200;
const CLONE_FILES: u32 = 0x0000_0400;
const CLONE_SIGHAND: u32 = 0x0000_0800;
const CLONE_THREAD: u32 = 0x0001_0000;
const CLONE_SYSVSEM: u32 = 0x0004_0000;

/// What unshare(2) gives the caller of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Unshared {
    /// The descriptor table.
    pub files: bool,
    /// The root and working directories, and the umask.
    pub fs: bool,
    /// The SEM_UNDO list, which it leaves.
    pub undo: bool,
    /// New namespaces, a mask of CLONE_NEW* flags.
    pub kinds: u32,
}

/// unshare(2)'s `flags`, for a caller whose process has another live thread if
/// `threaded`. The caller checks the privilege that `kinds` needs.
pub fn unshare(flags: u64, threaded: bool) -> Result<Unshared, i32> {
    // "can be specified ... in a single-threaded process", where they change
    // nothing.
    const SINGLE: u32 = CLONE_VM | CLONE_SIGHAND | CLONE_THREAD;
    let flags = u32::try_from(flags).map_err(|_| EINVAL)?;
    let new = |kind: Kind| flags & kind.flag() != 0;
    // CLONE_NEWUSER and CLONE_NEWPID "automatically imply CLONE_THREAD".
    let single = flags & SINGLE != 0 || new(Kind::User) || new(Kind::Pid);
    if flags & !(CLONE_FS | CLONE_FILES | CLONE_SYSVSEM | SINGLE | KINDS) != 0 || threaded && single {
        return Err(EINVAL);
    }
    Ok(Unshared {
        files: flags & CLONE_FILES != 0,
        // "CLONE_NEWNS ... automatically implies CLONE_FS", as CLONE_NEWUSER
        // does, and CLONE_NEWIPC CLONE_SYSVSEM.
        fs: flags & CLONE_FS != 0 || new(Kind::Mnt) || new(Kind::User),
        undo: flags & CLONE_SYSVSEM != 0 || new(Kind::Ipc),
        kinds: flags & KINDS,
    })
}

/// The new namespaces clone(2)'s `flags` ask for. EINVAL for a kind that has
/// none, and for sharing what the new namespace keeps apart: CLONE_FS with
/// CLONE_NEWNS or CLONE_NEWUSER, CLONE_SYSVSEM with CLONE_NEWIPC, and CLONE_THREAD with
/// CLONE_NEWUSER or CLONE_NEWPID. CLONE_NEWTIME is a bit of clone(2)'s exit
/// signal, and so no flag of it.
pub fn clone(flags: u64) -> Result<u32, i32> {
    let all = Kind::ALL.iter().fold(0, |mask, kind| mask | kind.flag()) & !Kind::Time.flag();
    let flags = flags as u32;
    let both = |a: u32, b: u32| flags & a != 0 && flags & b != 0;
    if flags & all & !KINDS != 0
        || both(CLONE_FS, Kind::Mnt.flag() | Kind::User.flag())
        || both(CLONE_THREAD, Kind::User.flag() | Kind::Pid.flag())
        || both(CLONE_SYSVSEM, Kind::Ipc.flag())
    {
        return Err(EINVAL);
    }
    Ok(flags & KINDS)
}

/// What a request on a namespace file gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// A new close-on-exec, read-only descriptor for the user namespace that owns it,
    /// the parent for a user namespace. EPERM if the caller is outside that one, or
    /// if there is none.
    Owner,
    /// The same for the parent of a user or a PID namespace.
    Parent,
    /// This CLONE_NEW* value.
    Type(u32),
    /// The namespace's owner, stored at the argument.
    OwnerUid,
    /// The number here of what the argument numbers in the PID namespace, or
    /// with `there` the reverse. With `group` its process's.
    Number { there: bool, group: bool },
}

pub fn ioctl(kind: Kind, request: u32) -> Result<Answer, i32> {
    match (request, kind) {
        (NS_GET_NSTYPE, _) => Ok(Answer::Type(kind.flag())),
        (NS_GET_USERNS, _) => Ok(Answer::Owner),
        (NS_GET_PARENT, Kind::User | Kind::Pid) => Ok(Answer::Parent),
        (NS_GET_PARENT, _) => Err(EINVAL),
        (NS_GET_OWNER_UID, Kind::User) => Ok(Answer::OwnerUid),
        (NS_GET_OWNER_UID, _) => Err(EINVAL),
        (NS_GET_PID_FROM_PIDNS, Kind::Pid) => Ok(Answer::Number { there: false, group: false }),
        (NS_GET_TGID_FROM_PIDNS, Kind::Pid) => Ok(Answer::Number { there: false, group: true }),
        (NS_GET_PID_IN_PIDNS, Kind::Pid) => Ok(Answer::Number { there: true, group: false }),
        (NS_GET_TGID_IN_PIDNS, Kind::Pid) => Ok(Answer::Number { there: true, group: true }),
        _ => Err(ENOTTY),
    }
}

/// The kinds setns joins through a namespace file: its own, when `nstype`
/// is 0 or names it.
pub fn one(kind: Kind, nstype: u32) -> Result<u32, i32> {
    if nstype == 0 || nstype == kind.flag() {
        Ok(kind.flag())
    } else {
        Err(EINVAL)
    }
}

/// The kinds setns joins through a pidfd: `nstype`, a set of one or more.
pub fn several(nstype: u32) -> Result<u32, i32> {
    let known = Kind::ALL.iter().fold(0, |mask, kind| mask | kind.flag());
    if nstype != 0 && nstype & !known == 0 {
        Ok(nstype)
    } else {
        Err(EINVAL)
    }
}

/// The order in which setns joins the namespaces of a process: its user namespace
/// first, whose capabilities the others are then asked of.
pub const ORDER: [Kind; 8] =
    [Kind::User, Kind::Mnt, Kind::Uts, Kind::Ipc, Kind::Pid, Kind::Cgroup, Kind::Net, Kind::Time];
