//! Time-related syscall wrappers
//!
//! This module provides both POSIX-named syscall wrappers (clock_gettime) and
//! Rust-idiomatic convenience functions (now_monotonic, now_realtime, sleep_ms).
//! Both layers coexist for flexibility.

use crate::error::Error;
use crate::syscall::{nr, raw};
use crate::types::{clock, Timespec};

/// Get the current time from a clock.
///
/// # Arguments
/// * `clock_id` - Which clock to query (CLOCK_REALTIME or CLOCK_MONOTONIC)
/// * `ts` - Timespec struct to fill with the result
///
/// # Returns
/// `Ok(())` on success, `Err(Error)` on error.
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::time::{clock_gettime, CLOCK_MONOTONIC};
/// use libbreenix::Timespec;
///
/// let mut ts = Timespec::new();
/// clock_gettime(CLOCK_MONOTONIC, &mut ts).unwrap();
/// // ts now contains the monotonic time
/// ```
#[inline]
pub fn clock_gettime(clock_id: u32, ts: &mut Timespec) -> Result<(), Error> {
    if let Some(time) = try_clock_gettime(clock_id) {
        *ts = time;
        return Ok(());
    }
    let ret = unsafe {
        raw::syscall2(nr::CLOCK_GETTIME, clock_id as u64, ts as *mut Timespec as u64)
    };
    Error::from_syscall(ret as i64).map(|_| ())
}

/// Read a supported clock from the kernel's data page. `None` requests the syscall.
#[inline]
pub fn try_clock_gettime(clock_id: u32) -> Option<Timespec> {
    #[cfg(target_os = "breenix")]
    return user_clock::read(clock_id);
    #[cfg(not(target_os = "breenix"))]
    {
        let _ = clock_id;
        None
    }
}

/// Initialize the userspace clock from the original exec auxiliary vector.
///
/// # Safety
/// `auxv` must point to the kernel-supplied, AT_NULL-terminated vector.
pub unsafe fn init_clock_from_auxv(auxv: *const usize) {
    #[cfg(target_os = "breenix")]
    unsafe { user_clock::init(auxv) };
    #[cfg(not(target_os = "breenix"))]
    let _ = auxv;
}

#[cfg(target_os = "breenix")]
mod user_clock {
    use super::{clock, Timespec};
    use crate::clock_page::ClockPage;
    use core::sync::atomic::{fence, AtomicPtr, Ordering};

    static PAGE: AtomicPtr<ClockPage> = AtomicPtr::new(core::ptr::null_mut());
    const UNAVAILABLE: *mut ClockPage = core::ptr::NonNull::<ClockPage>::dangling().as_ptr();
    const NANOS_PER_SECOND: u64 = 1_000_000_000;

    pub(super) unsafe fn init(mut auxv: *const usize) {
        // SAFETY: the startup code passes the original, terminated vector.
        unsafe {
            while auxv.read() != 0 {
                if auxv.read() as u64 == crate::auxv::AT_BREENIX_CLOCK {
                    cache_address(auxv.add(1).read());
                    return;
                }
                auxv = auxv.add(2);
            }
        }
        cache_address(0);
    }

    fn cache_address(address: usize) -> *mut ClockPage {
        let ptr = if address == 0 { UNAVAILABLE } else { address as *mut ClockPage };
        PAGE.store(ptr, Ordering::Release);
        ptr
    }

    // An application and its separately linked libc can contain different
    // copies of libbreenix. The application's copy discovers the same page
    // from libc's saved auxv the first time it needs a clock.
    #[cfg(feature = "std")]
    #[cold]
    fn discover() -> *mut ClockPage {
        unsafe extern "C" {
            fn getauxval(kind: u64) -> u64;
            fn __errno_location() -> *mut i32;
        }
        let address = unsafe {
            let errno = __errno_location();
            let saved = errno.read();
            let address = getauxval(crate::auxv::AT_BREENIX_CLOCK);
            errno.write(saved);
            address
        };
        cache_address(address as usize)
    }

    #[inline]
    fn counter() -> u64 {
        #[cfg(target_arch = "aarch64")]
        {
            // Arm ARM, Generic Timer: ISB orders the virtual counter sample.
            let ticks;
            unsafe {
                core::arch::asm!(
                    "isb", "mrs {ticks}, cntvct_el0", "isb",
                    ticks = out(reg) ticks,
                    options(nostack, preserves_flags),
                );
            }
            ticks
        }
        #[cfg(target_arch = "x86_64")]
        {
            // Intel SDM, RDTSC: order the sample between surrounding instructions.
            let (lo, hi): (u32, u32);
            unsafe {
                core::arch::asm!(
                    "lfence", "rdtsc", "lfence",
                    out("eax") lo, out("edx") hi,
                    options(nostack, preserves_flags),
                );
            }
            (u64::from(hi) << 32) | u64::from(lo)
        }
    }

    #[inline]
    fn monotonic(page: &ClockPage) -> (u64, u64) {
        let hz = page.frequency;
        let ticks = counter().saturating_sub(page.monotonic_base_ticks);
        let seconds = ticks / hz;
        let remainder = ticks % hz;
        // CNTFRQ_EL0 has a 32-bit frequency field.
        #[cfg(target_arch = "aarch64")]
        let nanos = remainder * NANOS_PER_SECOND / hz;
        #[cfg(target_arch = "x86_64")]
        let nanos = (u128::from(remainder) * u128::from(NANOS_PER_SECOND) / u128::from(hz)) as u64;
        (seconds, nanos)
    }

    #[inline]
    pub(super) fn read(clock_id: u32) -> Option<Timespec> {
        if clock_id != clock::MONOTONIC && clock_id != clock::REALTIME {
            return None;
        }
        let ptr = PAGE.load(Ordering::Acquire);
        #[cfg(feature = "std")]
        let ptr = if ptr.is_null() { discover() } else { ptr };
        if ptr.is_null() || ptr == UNAVAILABLE {
            return None;
        }
        // SAFETY: the address came from the kernel's lifetime mapping in auxv.
        let page = unsafe { &*ptr };
        if page.frequency == 0 {
            return None;
        }
        if clock_id == clock::MONOTONIC {
            let (seconds, nanos) = monotonic(page);
            return Some(Timespec { tv_sec: seconds as i64, tv_nsec: nanos as i64 });
        }

        for _ in 0..3 {
            // The page is read-only here, and `core::sync::atomic` defines only
            // small relaxed loads of such memory. The fence orders the fields
            // after this load.
            let seq = page.sequence.load(Ordering::Relaxed);
            if seq & 1 != 0 {
                continue;
            }
            fence(Ordering::Acquire);
            let offset_seconds = page.realtime_seconds.load(Ordering::Relaxed);
            let offset_nanos = page.realtime_nanos.load(Ordering::Relaxed);
            let slew_start = page.slew_start.load(Ordering::Relaxed);
            let slew_delta = page.slew_delta.load(Ordering::Relaxed);
            let rate = page.rate.load(Ordering::Relaxed);
            let (seconds, nanos) = monotonic(page);
            fence(Ordering::Acquire);
            if page.sequence.load(Ordering::Relaxed) != seq {
                continue;
            }
            let elapsed = seconds.saturating_mul(NANOS_PER_SECOND).saturating_add(nanos);
            let slew = crate::clock_slew::correction(slew_delta, elapsed.saturating_sub(slew_start), rate);
            let subsec = (nanos + offset_nanos) as i64 + slew;
            return Some(Timespec {
                tv_sec: (seconds as i64)
                    .wrapping_add(offset_seconds)
                    .wrapping_add(subsec.div_euclid(NANOS_PER_SECOND as i64)),
                tv_nsec: subsec.rem_euclid(NANOS_PER_SECOND as i64),
            });
        }
        None
    }
}

/// Set the system clock.
///
/// Only CLOCK_REALTIME is supported. Adjusts the kernel's boot wall time
/// so that subsequent clock_gettime(CLOCK_REALTIME) calls return the new time.
///
/// # Arguments
/// * `clock_id` - Must be CLOCK_REALTIME
/// * `ts` - The new time to set
///
/// # Returns
/// `Ok(())` on success, `Err(Error)` on error.
#[inline]
pub fn clock_settime(clock_id: u32, ts: &Timespec) -> Result<(), Error> {
    let ret = unsafe {
        raw::syscall2(nr::CLOCK_SETTIME, clock_id as u64, ts as *const Timespec as u64)
    };
    Error::from_syscall(ret as i64).map(|_| ())
}

/// Get current wall-clock (real) time.
///
/// # Returns
/// `Ok(Timespec)` with current time, or `Err(Error)` on failure.
#[inline]
pub fn now_realtime() -> Result<Timespec, Error> {
    let mut ts = Timespec::new();
    clock_gettime(clock::REALTIME, &mut ts)?;
    Ok(ts)
}

/// Get current monotonic time (time since boot).
///
/// # Returns
/// `Ok(Timespec)` with monotonic time, or `Err(Error)` on failure.
#[inline]
pub fn now_monotonic() -> Result<Timespec, Error> {
    let mut ts = Timespec::new();
    clock_gettime(clock::MONOTONIC, &mut ts)?;
    Ok(ts)
}

/// Sleep for the specified number of milliseconds.
///
/// Uses the nanosleep syscall which blocks the thread in the kernel scheduler,
/// allowing other threads to run. The kernel wakes us via timer expiry.
///
/// # Arguments
/// * `ms` - Number of milliseconds to sleep
///
/// # Returns
/// `Ok(())` on success, `Err(Error)` on error.
#[inline]
pub fn sleep_ms(ms: u64) -> Result<(), Error> {
    let req = Timespec {
        tv_sec: (ms / 1000) as i64,
        tv_nsec: ((ms % 1000) * 1_000_000) as i64,
    };
    nanosleep(&req)
}

/// Sleep for the specified duration using the nanosleep syscall.
///
/// Unlike `sleep_ms` which busy-waits, this suspends the process until
/// the kernel timer expires.
///
/// # Arguments
/// * `req` - Requested sleep duration
///
/// # Returns
/// `Ok(())` on success, `Err(Error)` on error (typically EINTR if interrupted by a signal).
#[inline]
pub fn nanosleep(req: &Timespec) -> Result<(), Error> {
    let ret = unsafe {
        raw::syscall2(nr::NANOSLEEP, req as *const Timespec as u64, 0)
    };
    Error::from_syscall(ret as i64).map(|_| ())
}

// Re-export clock constants for convenience
pub use crate::types::clock::{MONOTONIC as CLOCK_MONOTONIC, REALTIME as CLOCK_REALTIME};
