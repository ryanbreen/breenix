//! Core scheduling cookies, for coresched, and the utilization clamps of
//! sched_setattr(2), for uclampset.
//!
//! prctl(2)'s PR_SCHED_CORE (62) takes an operation (GET 0, CREATE 1,
//! SHARE_TO 2, SHARE_FROM 3), a PID, a scope (thread 0, thread group 1,
//! process group 2), and for GET the address of a 64-bit cookie. The numbers
//! are the rust-lang libc crate's. A kernel without core scheduling, Breenix
//! among them (Breenix PR #4413), answers EINVAL, and one without SMT ENODEV.
//!
//! struct sched_attr is sched_setattr(2)'s, with the two utilization fields
//! that bring it to 56 bytes. The flags and system call numbers are the libc
//! crate's. A kernel without clamps, Breenix among them, answers EOPNOTSUPP.
//!
//! Other hosts have neither call and answer ENOSYS.
use std::io;

/// SCHED_FLAG_RESET_ON_FORK.
pub const RESET_ON_FORK: u64 = 0x01;
/// SCHED_FLAG_UTIL_CLAMP_MIN.
pub const UTIL_CLAMP_MIN: u64 = 0x20;
/// SCHED_FLAG_UTIL_CLAMP_MAX.
pub const UTIL_CLAMP_MAX: u64 = 0x40;

/// struct sched_attr (sched_setattr(2)).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchedAttr {
    size: u32,
    pub policy: u32,
    pub flags: u64,
    pub nice: i32,
    pub priority: u32,
    pub runtime: u64,
    pub deadline: u64,
    pub period: u64,
    pub util_min: u32,
    pub util_max: u32,
}

const SIZE: u32 = std::mem::size_of::<SchedAttr>() as u32;
const _: () = assert!(SIZE == 56);

/// Whom PR_SCHED_CORE's cookie operations reach from the PID given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Scope {
    Thread = 0,
    ThreadGroup = 1,
    ProcessGroup = 2,
}

const GET: u32 = 0;
const CREATE: u32 = 1;
const SHARE_TO: u32 = 2;
const SHARE_FROM: u32 = 3;

/// The core scheduling cookie of a thread; 0 is none, and a `pid` of 0 is
/// the caller.
pub fn core_cookie(pid: u32) -> io::Result<u64> {
    let mut cookie = 0u64;
    host::sched_core(GET, pid, Scope::Thread, Some(&mut cookie))?;
    Ok(cookie)
}

/// Give `pid`, and the rest of its scope, a new cookie.
pub fn core_create(pid: u32, scope: Scope) -> io::Result<()> {
    host::sched_core(CREATE, pid, scope, None)
}

/// Give the caller's cookie to `pid` and the rest of its scope.
pub fn core_share_to(pid: u32, scope: Scope) -> io::Result<()> {
    host::sched_core(SHARE_TO, pid, scope, None)
}

/// Take the cookie of the thread `pid` for the caller.
pub fn core_share_from(pid: u32) -> io::Result<()> {
    host::sched_core(SHARE_FROM, pid, Scope::Thread, None)
}

/// sched_getattr(2); a `pid` of 0 is the caller.
pub fn getattr(pid: u32) -> io::Result<SchedAttr> {
    let mut attr = SchedAttr::default();
    host::sched_getattr(pid, &mut attr)?;
    Ok(attr)
}

/// sched_setattr(2); a `pid` of 0 is the caller.
pub fn setattr(pid: u32, attr: &SchedAttr) -> io::Result<()> {
    host::sched_setattr(pid, &SchedAttr { size: SIZE, ..*attr })
}

#[cfg(target_os = "linux")]
mod host {
    use super::*;
    use std::ffi::{c_long, c_ulong};

    #[cfg(target_arch = "x86_64")]
    const SETATTR: c_long = 314;
    #[cfg(target_arch = "x86_64")]
    const GETATTR: c_long = 315;
    #[cfg(target_arch = "aarch64")]
    const SETATTR: c_long = 274;
    #[cfg(target_arch = "aarch64")]
    const GETATTR: c_long = 275;

    extern "C" {
        fn prctl(option: i32, ...) -> i32;
        fn syscall(number: c_long, ...) -> c_long;
    }

    fn result(ret: c_long) -> io::Result<()> {
        if ret < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn sched_core(op: u32, pid: u32, scope: Scope, cookie: Option<&mut u64>) -> io::Result<()> {
        let address = cookie.map_or(std::ptr::null_mut(), |c| c as *mut u64);
        // SAFETY: only GET writes, one 64-bit cookie at an exclusive borrow
        // that lives through the call; the other operations take null.
        result(c_long::from(unsafe {
            prctl(62, c_ulong::from(op), c_ulong::from(pid), scope as c_ulong, address)
        }))
    }

    pub fn sched_getattr(pid: u32, attr: &mut SchedAttr) -> io::Result<()> {
        // SAFETY: the kernel writes at most SIZE bytes, the whole of the
        // exclusively borrowed structure, whose fields admit any bits.
        result(unsafe { syscall(GETATTR, c_long::from(pid), attr as *mut SchedAttr, c_long::from(SIZE), 0 as c_long) })
    }

    pub fn sched_setattr(pid: u32, attr: &SchedAttr) -> io::Result<()> {
        // SAFETY: the kernel reads the SIZE bytes the structure's own size
        // field gives, from a borrow that lives through the call.
        result(unsafe { syscall(SETATTR, c_long::from(pid), attr as *const SchedAttr, 0 as c_long) })
    }
}

#[cfg(target_os = "breenix")]
mod host {
    use super::*;
    use libbreenix::syscall::raw;

    #[cfg(target_arch = "x86_64")]
    mod nr {
        pub const PRCTL: u64 = 157;
        pub const SETATTR: u64 = 314;
        pub const GETATTR: u64 = 315;
    }
    #[cfg(target_arch = "aarch64")]
    mod nr {
        pub const PRCTL: u64 = 167;
        pub const SETATTR: u64 = 274;
        pub const GETATTR: u64 = 275;
    }

    fn result(ret: u64) -> io::Result<()> {
        let ret = ret as i64;
        if ret < 0 {
            return Err(io::Error::from_raw_os_error(-ret as i32));
        }
        Ok(())
    }

    pub fn sched_core(op: u32, pid: u32, scope: Scope, cookie: Option<&mut u64>) -> io::Result<()> {
        let address = cookie.map_or(0, |c| c as *mut u64 as u64);
        // SAFETY: only GET writes, one 64-bit cookie at an exclusive borrow
        // that lives through the call; the other operations take 0.
        result(unsafe { raw::syscall5(nr::PRCTL, 62, op.into(), pid.into(), scope as u64, address) })
    }

    pub fn sched_getattr(pid: u32, attr: &mut SchedAttr) -> io::Result<()> {
        // SAFETY: the kernel writes at most SIZE bytes, the whole of the
        // exclusively borrowed structure, whose fields admit any bits.
        result(unsafe { raw::syscall4(nr::GETATTR, pid.into(), attr as *mut SchedAttr as u64, SIZE.into(), 0) })
    }

    pub fn sched_setattr(pid: u32, attr: &SchedAttr) -> io::Result<()> {
        // SAFETY: the kernel reads the SIZE bytes the structure's own size
        // field gives, from a borrow that lives through the call.
        result(unsafe { raw::syscall3(nr::SETATTR, pid.into(), attr as *const SchedAttr as u64, 0) })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
mod host {
    use super::*;

    // intro(2) on macOS and FreeBSD: ENOSYS is 78.
    fn missing() -> io::Error {
        io::Error::from_raw_os_error(78)
    }

    pub fn sched_core(_: u32, _: u32, _: Scope, _: Option<&mut u64>) -> io::Result<()> {
        Err(missing())
    }

    pub fn sched_getattr(_: u32, _: &mut SchedAttr) -> io::Result<()> {
        Err(missing())
    }

    pub fn sched_setattr(_: u32, _: &SchedAttr) -> io::Result<()> {
        Err(missing())
    }
}
