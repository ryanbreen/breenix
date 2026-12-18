//! Convert the command mask to a native sigset_t at the C boundary.
use super::Time;
use crate::os::posix::checked;
use crate::signal::{sigmask, Sigaction};
use std::io;
use std::{ptr, time::Duration};

// sigsetops(3) and sigaction(2), Linux LP64. notifications tests the
// mask offset, handler delivery, blocking, and timed consumption.
// The mask is opaque storage, accessed only by the POSIX set operations.
#[derive(Default)]
#[repr(C)]
#[cfg(target_os = "linux")]
struct Set([u64; 16]);

// FreeBSD sigaction(2) and sigsetops(3), masks_and_actions and
// launcher_signals. The flags precede the four native mask words.
#[cfg(target_os = "freebsd")]
#[derive(Default)]
#[repr(C)]
struct Set([u32; 4]);

#[derive(Default)]
#[repr(C)]
struct Action {
    handler: usize,
    #[cfg(target_os = "freebsd")]
    flags: u32,
    mask: Set,
    #[cfg(target_os = "linux")]
    flags: u32,
    #[cfg(target_os = "linux")]
    restorer: usize,
}

extern "C" {
    fn sigfillset(set: *mut Set) -> i32;
    fn sigemptyset(set: *mut Set) -> i32;
    fn sigaddset(set: *mut Set, sig: i32) -> i32;
    fn sigismember(set: *const Set, sig: i32) -> i32;
    fn pthread_sigmask(how: i32, set: *const Set, old: *mut Set) -> i32;
    fn sigsuspend(set: *const Set) -> i32;
    fn sigtimedwait(set: *const Set, info: *mut std::ffi::c_void, timeout: *const Time) -> i32;
    #[link_name = "sigaction"]
    fn action(sig: i32, new: *const Action, old: *mut Action) -> i32;
}

/// sigsetops(3) excludes signals reserved by the threading runtime.
pub fn signal_mask() -> io::Result<u64> {
    let mut set = Set::default();
    // SAFETY: sigfillset initializes one writable sigset_t.
    checked(unsafe { sigfillset(&mut set) })?;
    set.bits()
}

impl Set {
    fn from_bits(bits: u64) -> io::Result<Self> {
        let mut set = Self::default();
        // SAFETY: initialize before inserting members into this live set.
        unsafe {
            checked(sigemptyset(&mut set))?;
            for n in 1..=64 {
                if bits & sigmask(n) != 0 {
                    checked(sigaddset(&mut set, n))?;
                }
            }
        }
        Ok(set)
    }
    fn bits(&self) -> io::Result<u64> {
        let mut bits = 0;
        for n in 1..=64 {
            // SAFETY: self contains a set returned by a successful query.
            let member = unsafe { sigismember(self, n) };
            checked(member)?;
            if member != 0 {
                bits |= sigmask(n);
            }
        }
        Ok(bits)
    }
}

pub fn sigprocmask(how: i32, set: Option<&u64>, old: Option<&mut u64>) -> io::Result<()> {
    let next = set.copied().map(Set::from_bits).transpose()?;
    let mut saved = Set::default();
    // SAFETY: both sets live through the call. pthread_sigmask(3)
    // returns the error number itself, including in multithreaded callers.
    let rc = unsafe {
        pthread_sigmask(
            how,
            next.as_ref().map_or(ptr::null(), ptr::from_ref),
            &mut saved,
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    if let Some(out) = old {
        *out = saved.bits()?;
    }
    Ok(())
}

pub(crate) fn suspend(bits: u64) -> io::Result<()> {
    let set = Set::from_bits(bits)?;
    // SAFETY: the initialized mask outlives sigsuspend(2).
    checked(unsafe { sigsuspend(&set) })
}

pub fn wait_signal(bits: u64, remaining: Option<Duration>) -> io::Result<Option<i32>> {
    let set = Set::from_bits(bits)?;
    let timeout = remaining.map(|d| Time {
        sec: i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        nsec: d.subsec_nanos().into(),
    });
    // SAFETY: sigtimedwait(2) reads the live set and optional timeout.
    let n = unsafe {
        sigtimedwait(
            &set,
            ptr::null_mut(),
            timeout.as_ref().map_or(ptr::null(), ptr::from_ref),
        )
    };
    match checked(n) {
        Ok(()) => Ok(Some(n)),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn sigaction(sig: i32, new: Option<&Sigaction>, old: Option<&mut Sigaction>) -> io::Result<()> {
    let next = match new {
        Some(a) => Some(Action {
            handler: a.handler as usize,
            mask: Set::from_bits(a.mask)?,
            flags: a.flags as u32,
            #[cfg(target_os = "linux")]
            restorer: a.restorer as usize,
        }),
        None => None,
    };
    let mut saved = Action::default();
    // SAFETY: action records are disjoint, with null for omitted arguments.
    checked(unsafe {
        action(
            sig,
            next.as_ref().map_or(ptr::null(), ptr::from_ref),
            if old.is_some() {
                &mut saved
            } else {
                ptr::null_mut()
            },
        )
    })?;
    if let Some(out) = old {
        *out = Sigaction {
            handler: saved.handler as u64,
            mask: saved.mask.bits()?,
            flags: saved.flags.into(),
            #[cfg(target_os = "freebsd")]
            restorer: 0,
            #[cfg(target_os = "linux")]
            restorer: saved.restorer as u64,
        };
    }
    Ok(())
}
