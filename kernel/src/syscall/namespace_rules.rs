//! What ioctl_ns(2) and setns(2) answer. Where the pages leave the order of
//! two refusals open, it is the order Linux 7.0 gave when asked
//! (`docs/users/namespaces.md`).

use super::errno::{EINVAL, ENOTTY, EPERM, EUSERS};
use crate::process::namespace::Kind;

/// ioctl_ns(2)'s requests (rust-lang libc crate).
const NS_GET_USERNS: u32 = 0xb701;
const NS_GET_PARENT: u32 = 0xb702;
const NS_GET_NSTYPE: u32 = 0xb703;
const NS_GET_OWNER_UID: u32 = 0xb704;

/// What a request on a namespace file gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// A new close-on-exec, read-only descriptor for this namespace.
    Open(Kind),
    /// This CLONE_NEW* value.
    Type(u32),
    /// The namespace's owner, stored at the argument.
    OwnerUid,
}

/// The initial user namespace owns the others and has no owner of its own;
/// it and the initial PID namespace have no parent.
pub fn ioctl(kind: Kind, request: u32) -> Result<Answer, i32> {
    match (request, kind) {
        (NS_GET_NSTYPE, _) => Ok(Answer::Type(kind.flag())),
        (NS_GET_USERNS, Kind::User) => Err(EPERM),
        (NS_GET_USERNS, _) => Ok(Answer::Open(Kind::User)),
        (NS_GET_PARENT, Kind::User | Kind::Pid) => Err(EPERM),
        (NS_GET_PARENT, _) => Err(EINVAL),
        (NS_GET_OWNER_UID, Kind::User) => Ok(Answer::OwnerUid),
        (NS_GET_OWNER_UID, _) => Err(EINVAL),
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

/// What setns asks of the calling thread.
#[derive(Clone, Copy, Debug)]
pub struct Caller {
    pub privileged: bool,
    /// Its process has another live thread.
    pub threaded: bool,
    /// Another thread or process shares its root and working directory
    /// (CLONE_FS).
    pub shares_fs: bool,
}

/// Whether `caller` may join the initial namespace of each kind in `kinds`,
/// a mask of CLONE_NEW* flags. The caller is already in that user
/// namespace, which setns(2) does not let it join again.
pub fn join(kinds: u32, caller: Caller) -> Result<(), i32> {
    const ORDER: [Kind; 8] =
        [Kind::User, Kind::Mnt, Kind::Uts, Kind::Ipc, Kind::Pid, Kind::Cgroup, Kind::Net, Kind::Time];
    for kind in ORDER.into_iter().filter(|kind| kinds & kind.flag() != 0) {
        match kind {
            Kind::User => return Err(EINVAL),
            Kind::Time if caller.threaded => return Err(EUSERS),
            _ if !caller.privileged => return Err(EPERM),
            Kind::Mnt if caller.shares_fs => return Err(EINVAL),
            _ => {}
        }
    }
    Ok(())
}
