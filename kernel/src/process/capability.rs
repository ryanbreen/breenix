//! Capabilities as the user IDs give them (K50, `docs/users/capabilities.md`).
//!
//! Privilege on Breenix is an effective user ID of 0, with no finer split
//! (`docs/users/design.md`, section 2). capget(2) and `/proc/<pid>/status`
//! report that model as capability sets, and each request that would have
//! to split it is refused, so no answer names a set the kernel does not
//! enforce:
//! - The effective set is full at effective user ID 0 and empty otherwise.
//!   The permitted set is full while the real, effective, or saved user ID is 0,
//!   since that process may take effective user ID 0 again. These are the
//!   sets capabilities(7) gives under "Effect of user ID changes on
//!   capabilities".
//! - The inheritable and ambient sets are empty: an exec carries privilege
//!   through the user IDs alone.
//! - The bounding set is full: an exec of a set-user-ID-root program gives
//!   each privilege there is. no_new_privs is what withholds them
//!   (`ProcessCredentials::after_exec`).
//!
//! Sources: capget(2) for the versions, both structures, and the errors;
//! prctl(2) and its PR_SET_NO_NEW_PRIVS, PR_GET_NO_NEW_PRIVS, PR_CAPBSET_READ,
//! PR_CAPBSET_DROP, PR_CAP_AMBIENT, PR_GET_SECUREBITS, and PR_SET_SECUREBITS
//! pages (2const) for the requests; and the rust-lang libc crate (0.2.192,
//! `linux_like/linux_l4re_shared.rs`) for their numbers. The crate lacks
//! the capability numbers: the last one, CAP_CHECKPOINT_RESTORE, is 40 in the
//! published ABI header <linux/capability.h>, an interface fact, and in
//! `/proc/sys/kernel/cap_last_cap` on Linux 7.0. What the pages leave open
//! (extra arguments, bits past the last capability) follows what Linux 7.0
//! answered to a probe written from the pages.

use crate::syscall::errno::{EINVAL, EPERM};

/// The last capability, which `/proc/sys/kernel/cap_last_cap` reports
/// (proc_sys_kernel(5)).
pub const LAST_CAP: u32 = 40;
/// Each capability's bit.
pub const ALL: u64 = (1 << (LAST_CAP + 1)) - 1;

/// _LINUX_CAPABILITY_VERSION_1 to _3 (capget(2)).
const VERSION_1: u32 = 0x1998_0330;
const VERSION_2: u32 = 0x2007_1026;
/// The version the kernel prefers, which a call with an unknown one gets back.
pub const VERSION_3: u32 = 0x2008_0522;

/// How many `Data` elements a call of `version` passes (capget(2)
/// _LINUX_CAPABILITY_U32S_*), if there is such a version.
pub fn elements(version: u32) -> Option<usize> {
    match version {
        VERSION_1 => Some(1),
        VERSION_2 | VERSION_3 => Some(2),
        _ => None,
    }
}

/// struct __user_cap_header_struct (capget(2)).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub version: u32,
    pub pid: i32,
}

/// struct __user_cap_data_struct (capget(2)): element 0 holds capabilities 0
/// to 31, element 1 those from 32.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Data {
    pub effective: u32,
    pub permitted: u32,
    pub inheritable: u32,
}

/// A thread's effective, permitted, and inheritable sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sets {
    pub effective: u64,
    pub permitted: u64,
    pub inheritable: u64,
}

impl Sets {
    /// The sets the real, effective, and saved user IDs give.
    pub fn of(ids: [u32; 3]) -> Self {
        let full = |held: bool| if held { ALL } else { 0 };
        Self { effective: full(ids[1] == 0), permitted: full(ids.contains(&0)), inheritable: 0 }
    }

    pub fn to_data(self) -> [Data; 2] {
        [0, 32].map(|shift| Data {
            effective: (self.effective >> shift) as u32,
            permitted: (self.permitted >> shift) as u32,
            inheritable: (self.inheritable >> shift) as u32,
        })
    }
}

/// The sets a capset(2) call passed; a version 1 call leaves the second
/// element 0.
pub fn from_data(data: &[Data; 2]) -> Sets {
    let join = |pick: fn(&Data) -> u32| u64::from(pick(&data[1])) << 32 | u64::from(pick(&data[0]));
    Sets { effective: join(|d| d.effective), permitted: join(|d| d.permitted), inheritable: join(|d| d.inheritable) }
}

/// capset(2) by a thread that holds `now`: it succeeds when `new` names
/// the same sets, whatever bits it has past the last capability. EPERM for the
/// additions the page refuses. EINVAL for a change it would allow and the
/// user IDs cannot express, such as root without one capability: storing it
/// would claim a limit the kernel does not enforce.
pub fn check_set(now: Sets, new: Sets) -> Result<(), i32> {
    let new = Sets { effective: new.effective & ALL, permitted: new.permitted & ALL, inheritable: new.inheritable & ALL };
    if new.permitted & !now.permitted != 0
        || new.effective & !new.permitted != 0
        || new.inheritable & !(now.inheritable | now.permitted) != 0
    {
        return Err(EPERM);
    }
    if new == now {
        Ok(())
    } else {
        Err(EINVAL)
    }
}

const PR_CAPBSET_READ: u32 = 23;
const PR_CAPBSET_DROP: u32 = 24;
const PR_GET_SECUREBITS: u32 = 27;
const PR_SET_SECUREBITS: u32 = 28;
const PR_SET_NO_NEW_PRIVS: u32 = 38;
const PR_GET_NO_NEW_PRIVS: u32 = 39;
const PR_CAP_AMBIENT: u32 = 47;
const PR_CAP_AMBIENT_IS_SET: u64 = 1;
const PR_CAP_AMBIENT_RAISE: u64 = 2;
const PR_CAP_AMBIENT_LOWER: u64 = 3;
const PR_CAP_AMBIENT_CLEAR_ALL: u64 = 4;

/// What a prctl(2) request about privilege asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Set the calling thread's no_new_privs, for good.
    SetNoNewPrivs,
    /// Report the calling thread's no_new_privs.
    GetNoNewPrivs,
    /// The same answer for each caller.
    Answer(u64),
    /// This for a caller with privilege, and EPERM for one without.
    Privileged(Result<u64, i32>),
}

/// The request prctl(2) `option` makes with its four further arguments,
/// or its refusal, if `option` is one of these.
///
/// PR_CAPBSET_DROP and a nonzero PR_SET_SECUREBITS are stubs, since the
/// bounding set and the securebits would each hold back privilege that
/// Breenix grants by user ID. The drop is EPERM: its page also gives EINVAL
/// for a capability past the last, and a caller that drops each in turn
/// until EINVAL would take that for success. PR_CAP_AMBIENT_RAISE is
/// EPERM for each capability, as its page gives for one that is not
/// inheritable. The ambient set is empty, so lowering or clearing it is done.
pub fn request(option: u32, args: [u64; 4]) -> Option<Result<Request, i32>> {
    let valid = |cap: u64| cap <= u64::from(LAST_CAP);
    Some(match (option, args) {
        (PR_SET_NO_NEW_PRIVS, [1, 0, 0, 0]) => Ok(Request::SetNoNewPrivs),
        (PR_GET_NO_NEW_PRIVS, [0, 0, 0, 0]) => Ok(Request::GetNoNewPrivs),
        (PR_CAPBSET_READ, [cap, ..]) if valid(cap) => Ok(Request::Answer(1)),
        (PR_CAPBSET_DROP, [cap, ..]) if valid(cap) => Err(EPERM),
        (PR_CAPBSET_DROP, _) => Ok(Request::Privileged(Err(EINVAL))),
        (PR_GET_SECUREBITS, _) => Ok(Request::Answer(0)),
        (PR_SET_SECUREBITS, [0, ..]) => Ok(Request::Privileged(Ok(0))),
        (PR_SET_SECUREBITS, _) => Ok(Request::Privileged(Err(EINVAL))),
        (PR_CAP_AMBIENT, [PR_CAP_AMBIENT_IS_SET | PR_CAP_AMBIENT_LOWER, cap, 0, 0]) if valid(cap) => Ok(Request::Answer(0)),
        (PR_CAP_AMBIENT, [PR_CAP_AMBIENT_RAISE, cap, 0, 0]) if valid(cap) => Err(EPERM),
        (PR_CAP_AMBIENT, [PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0]) => Ok(Request::Answer(0)),
        (PR_SET_NO_NEW_PRIVS | PR_GET_NO_NEW_PRIVS | PR_CAPBSET_READ | PR_CAP_AMBIENT, _) => Err(EINVAL),
        _ => return None,
    })
}
