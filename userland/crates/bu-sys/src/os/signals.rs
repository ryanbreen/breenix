//! Convert the command mask to a native sigset_t at the C boundary.
use super::Time;
use crate::os::posix::checked;
use crate::signal::{sigmask, Sigaction};
use crate::Handler;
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
    // SAFETY: sigfillset(3) writes one sigset_t to the exclusive Set, which
    // is at least as large. Std has no signal sets.
    checked(unsafe { sigfillset(&mut set) })?;
    set.bits()
}

impl Set {
    fn from_bits(bits: u64) -> io::Result<Self> {
        let mut set = Self::default();
        // SAFETY: sigemptyset(3) writes one sigset_t to the exclusive Set,
        // which is at least as large. Std has no signal sets.
        checked(unsafe { sigemptyset(&mut set) })?;
        for n in (1..=64).filter(|&n| bits & sigmask(n) != 0) {
            // SAFETY: the set was initialized above, and sigaddset(3)
            // checks the number. Std has no signal sets.
            checked(unsafe { sigaddset(&mut set, n) })?;
        }
        Ok(set)
    }
    fn bits(&self) -> io::Result<u64> {
        let mut bits = 0;
        for n in 1..=64 {
            // SAFETY: a Set is filled by the system or by from_bits before it
            // is read, and sigismember(3) checks the number. Std has no signal
            // sets.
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
    // pthread_sigmask(3) returns the error number itself, including in
    // multithreaded callers.
    // SAFETY: the call reads an initialized set or null and writes one
    // sigset_t to a separate local. Std has no signal masks.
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
    // SAFETY: sigsuspend(2) only reads the initialized set, which outlives
    // the wait. Std cannot wait for a signal.
    checked(unsafe { sigsuspend(&set) })
}

pub fn wait_signal(bits: u64, remaining: Option<Duration>) -> io::Result<Option<i32>> {
    let set = Set::from_bits(bits)?;
    let timeout = remaining.map(|d| Time {
        sec: i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        nsec: d.subsec_nanos().into(),
    });
    // SAFETY: sigtimedwait(2) reads the initialized set and a live timeout
    // or null. A null info pointer requests no record. Std cannot wait for
    // a signal.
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
        Some(a) => {
            let (address, flags) = a.handler.to_system(a.flags)?;
            Some(Action {
                handler: address as usize,
                mask: Set::from_bits(a.mask)?,
                flags: flags as u32,
                // The C library supplies its own (sigaction(2)).
                #[cfg(target_os = "linux")]
                restorer: 0,
            })
        }
        None => None,
    };
    let mut saved = Action::default();
    // SAFETY: the call reads next or null and writes one record to saved unless
    // that is null. The records are separate locals with the host's layout. A
    // Handler names live code and supplies the flag for its arguments. Std has
    // no signal actions.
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
        let (handler, flags) = Handler::from_system(saved.handler as u64, saved.flags.into());
        *out = Sigaction {
            handler,
            mask: saved.mask.bits()?,
            flags,
        };
    }
    Ok(())
}
