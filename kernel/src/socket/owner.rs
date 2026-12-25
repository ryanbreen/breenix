//! A socket's owner: the process or process group that receives SIGURG when a
//! TCP peer sends urgent data (POSIX fcntl). F_SETOWN, F_SETOWN_EX, and the
//! ioctls FIOSETOWN and SIOCSPGRP set it. Every descriptor of the socket shares
//! it, and a socket that accept returns has none, as on Linux.

use alloc::sync::Arc;

use super::object::Socket;
use crate::syscall::errno::EINVAL;
use crate::syscall::signal::{self, Setter};

const F_OWNER_PID: i32 = 1;
const F_OWNER_PGRP: i32 = 2;

/// What a socket's SIGURG goes to, by its ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Process(u32),
    Group(u32),
}

impl Target {
    /// F_SETOWN's argument: a process ID, a negated process group ID, or 0 for
    /// no owner.
    pub fn from_int(value: i32) -> Result<Option<Target>, i32> {
        Ok(match value {
            0 => None,
            i32::MIN => return Err(EINVAL),
            1.. => Some(Target::Process(value.unsigned_abs())),
            _ => Some(Target::Group(value.unsigned_abs())),
        })
    }

    pub fn to_int(target: Option<Target>) -> i32 {
        match target {
            None => 0,
            Some(Target::Process(id)) => id as i32,
            Some(Target::Group(id)) => -(id as i32),
        }
    }

    /// F_SETOWN_EX's `struct f_owner_ex`, as (type, pid).
    pub fn from_ex([kind, id]: [i32; 2]) -> Result<Option<Target>, i32> {
        let id = u32::try_from(id).map_err(|_| EINVAL)?;
        match kind {
            F_OWNER_PID | F_OWNER_PGRP if id == 0 => Ok(None),
            F_OWNER_PID => Ok(Some(Target::Process(id))),
            F_OWNER_PGRP => Ok(Some(Target::Group(id))),
            _ => Err(EINVAL),
        }
    }

    pub fn to_ex(target: Option<Target>) -> [i32; 2] {
        match target {
            None => [F_OWNER_PID, 0],
            Some(Target::Process(id)) => [F_OWNER_PID, id as i32],
            Some(Target::Group(id)) => [F_OWNER_PGRP, id as i32],
        }
    }
}

/// An owner, and who named it: each signal needs that user's permission to
/// send it (POSIX fcntl). Process IDs are never given out twice, so an ID that
/// has ended names nobody else later.
#[derive(Clone, Copy)]
pub struct Owner {
    pub target: Target,
    pub setter: Setter,
}

/// Give `sk` an owner, or none. ESRCH when nothing has that ID. Thread context,
/// PROCESS_MANAGER not held.
pub fn set(sk: &Arc<Socket>, target: Option<Target>) -> Result<(), i32> {
    let owner = match target {
        Some(target) => {
            signal::owner_exists(target)?;
            Some(Owner { target, setter: Setter::current() })
        }
        None => None,
    };
    sk.common.set_owner(owner);
    sk.ops().owner_set(sk);
    Ok(())
}
