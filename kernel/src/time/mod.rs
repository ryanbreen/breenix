//! Public façade for time-related facilities.
//!
//! Time sources (in order of precision):
//! - TSC: Nanosecond precision (calibrated against PIT at boot)
//! - PIT: Millisecond precision (1000 Hz interrupt-driven)
//! - RTC: Second precision (CMOS real-time clock)

use crate::task::kthread::{self, KthreadHandle};
use core::sync::atomic::{AtomicI64, AtomicU64, Ordering};

#[cfg(target_arch = "aarch64")]
pub mod firmware_rtc;
pub mod rtc;
pub mod rtc_alarm;
#[path = "../../../libs/libbreenix/src/clock_slew.rs"]
mod slew;
pub(crate) mod rtc_tick;
mod discipline;
use discipline::Discipline;
pub(crate) use discipline::changes as adjtimex_changes;
pub(crate) use discipline::WallSample;
pub mod time;
pub mod timer;
pub(crate) mod wakeup;
pub(crate) mod deadlines;
pub mod tsc;
pub(crate) mod user_clock;

#[cfg(test)]
mod rtc_tests;

pub use rtc::DateTime;
#[allow(unused_imports)]
pub use time::Time;
pub use timer::{
    get_cpu_ticks, get_monotonic_time, get_monotonic_time_ns, get_ticks, timer_interrupt,
};

/// Initialize all time subsystems.
///
/// Calibrates TSC against PIT, unless boot already has, then initializes PIT
/// for periodic interrupts. Must be called before interrupts are enabled.
#[cfg(target_arch = "x86_64")]
pub fn init() {
    // Calibrate TSC first (uses PIT channel 2, doesn't need interrupts).
    // kernel_main calibrates it before drivers init; recalibrating would move
    // the monotonic clock's base.
    if !tsc::is_calibrated() {
        tsc::calibrate();
    }
    tsc::correct_rate();

    // Initialize PIT for periodic interrupts (channel 0)
    timer::init();
    user_clock::init();
    start_wall();
}

#[cfg(not(target_arch = "x86_64"))]
pub fn init() {
    timer::init();
}

/// Publish the user clock after the boot RTC and counter are ready.
#[cfg(target_arch = "aarch64")]
pub fn init_user_clock() {
    user_clock::init();
    start_wall();
}

/// Start the wall clock from the RTC's second. The monotonic clock ran for some
/// time before that second was read, and that time is not to count twice.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn start_wall() {
    let second = rtc::get_boot_wall_time();
    if second != 0 {
        let _ = update_wall(|clock, now| {
            clock.start_at(second, rtc::boot_read_at(), now);
            Ok(())
        });
    }
}

/// Milliseconds since boot on the clock behind /proc/uptime. The tick clock
/// (`get_monotonic_time`) starts later, so the two do not compare.
pub fn uptime_ms() -> u64 {
    let (seconds, nanos) = get_monotonic_time_ns();
    seconds * 1000 + nanos / 1_000_000
}

/// Get the current real (wall clock) time
/// This is calculated as boot_wall_time + monotonic_time_since_boot
pub fn get_real_time() -> DateTime {
    DateTime::from_unix_timestamp(current_unix_time().max(0) as u64)
}

/// Get high-resolution real (wall clock) time as (seconds, nanoseconds).
///
/// Returns the Unix timestamp with nanosecond precision by combining
/// the RTC boot time with TSC-based elapsed time.
pub fn get_real_time_ns() -> (i64, i64) {
    let ns = wall_sample().realtime();
    // Until the year 2262, one division of 64 bits.
    if let Ok(ns) = i64::try_from(ns) {
        return (ns.div_euclid(1_000_000_000), ns.rem_euclid(1_000_000_000));
    }
    (ns.div_euclid(1_000_000_000) as i64, ns.rem_euclid(1_000_000_000) as i64)
}

pub(crate) fn wall_sample() -> WallSample {
    loop {
        let seq = WALL_SEQUENCE.load(Ordering::Acquire);
        if seq & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }
        let offset_secs = WALL_OFFSET_SECS.load(Ordering::Relaxed);
        let offset_nanos = WALL_OFFSET_NANOS.load(Ordering::Relaxed);
        let rate = RATE.load(Ordering::Relaxed);
        let slew_start = SLEW_START.load(Ordering::Relaxed);
        let slew_delta = SLEW_DELTA.load(Ordering::Relaxed);
        let (mono_secs, mono_nanos) = get_monotonic_time_ns();
        core::sync::atomic::fence(Ordering::Acquire);
        if WALL_SEQUENCE.load(Ordering::Relaxed) != seq {
            continue;
        }
        return WallSample {
            monotonic: mono_secs.saturating_mul(1_000_000_000).saturating_add(mono_nanos),
            base_ns: (i128::from(rtc::get_boot_wall_time()) + i128::from(offset_secs))
                * 1_000_000_000 + i128::from(offset_nanos),
            start: slew_start,
            delta: slew_delta,
            rate,
        };
    }
}

/// Get the current Unix timestamp in seconds
///
/// Returns the number of seconds since the Unix epoch (1970-01-01 00:00:00 UTC).
/// This is useful for filesystem timestamps and other time-sensitive operations.
pub fn current_unix_time() -> i64 {
    get_real_time_ns().0
}

/// Seconds-resolution wall time using only atomic snapshots. Lifecycle hooks
/// under PM must not read a hardware clock or acquire a time/device lock.
pub fn current_unix_time_coarse() -> i64 {
    loop {
        let seq = WALL_SEQUENCE.load(Ordering::Acquire);
        if seq & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }
        let offset_secs = WALL_OFFSET_SECS.load(Ordering::Relaxed);
        let offset_nanos = WALL_OFFSET_NANOS.load(Ordering::Relaxed);
        let rate = RATE.load(Ordering::Relaxed);
        let slew_start = SLEW_START.load(Ordering::Relaxed);
        let slew_delta = SLEW_DELTA.load(Ordering::Relaxed);
        let mono = timer::coarse_monotonic_time_ns();
        let boot = rtc::get_boot_wall_time();
        core::sync::atomic::fence(Ordering::Acquire);
        if WALL_SEQUENCE.load(Ordering::Relaxed) == seq {
            let correction = slew::correction(slew_delta, mono.saturating_sub(slew_start), rate);
            let base = (i128::from(boot) + i128::from(offset_secs)) * 1_000_000_000
                + i128::from(mono) + i128::from(offset_nanos) + i128::from(correction);
            return base.div_euclid(1_000_000_000) as i64;
        }
    }
}

// Readers include interrupt context. Writers mask local interrupts while the
// sequence is odd, so an interrupt cannot wait on its own interrupted writer.
static SLEW_START: AtomicU64 = AtomicU64::new(0);
static SLEW_DELTA: AtomicI64 = AtomicI64::new(0);
static WALL_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static WALL_OFFSET_SECS: AtomicI64 = AtomicI64::new(0);
static WALL_OFFSET_NANOS: AtomicU64 = AtomicU64::new(0);

static RATE: AtomicI64 = AtomicI64::new(0);

/// What the readers' snapshot leaves out. A writer holds it from before the
/// sequence is odd until after, so a call that only asks for the clock's state
/// makes no reader wait. Its base counts from the boot RTC time, as the
/// snapshot's does.
static DISCIPLINE: crate::sync::IrqSpinLock<Discipline> = crate::sync::IrqSpinLock::new(Discipline::new());

/// The monotonic time in nanoseconds, and the boot RTC time in the same.
fn clock_bases() -> (u64, i128) {
    let (seconds, nanos) = get_monotonic_time_ns();
    let mono = seconds.saturating_mul(1_000_000_000).saturating_add(nanos);
    (mono, i128::from(rtc::get_boot_wall_time()) * 1_000_000_000)
}

/// The clock as it is, and the monotonic time.
fn read_wall() -> (Discipline, u64) {
    let mut clock = *DISCIPLINE.lock();
    let (mono, boot) = clock_bases();
    clock.base_ns += boot;
    (clock, mono)
}

/// Run `f` on the clock at the given monotonic time, and publish what it did.
/// After an error nothing has changed.
fn update_wall<T>(f: impl FnOnce(&mut Discipline, u64) -> Result<T, u64>) -> Result<T, u64> {
    // It masks interrupts, and keeps other writers out.
    let mut held = DISCIPLINE.lock();
    let seq = WALL_SEQUENCE.load(Ordering::Relaxed);
    WALL_SEQUENCE.store(seq.wrapping_add(1), Ordering::Relaxed);
    core::sync::atomic::fence(Ordering::Release);
    let (mono, boot) = clock_bases();
    let mut clock = *held;
    clock.base_ns += boot;
    let result = f(&mut clock, mono);
    clock.base_ns -= boot;
    if result.is_ok() && clock != *held {
        *held = clock;
        let secs = clock.base_ns.div_euclid(1_000_000_000) as i64;
        let nanos = clock.base_ns.rem_euclid(1_000_000_000) as u64;
        WALL_OFFSET_SECS.store(secs, Ordering::Relaxed);
        WALL_OFFSET_NANOS.store(nanos, Ordering::Relaxed);
        SLEW_START.store(clock.start, Ordering::Relaxed);
        SLEW_DELTA.store(clock.delta, Ordering::Relaxed);
        RATE.store(clock.rate(), Ordering::Relaxed);
        user_clock::publish_wall(secs, nanos, clock.start, clock.delta, clock.rate());
    }
    WALL_SEQUENCE.store(seq.wrapping_add(2), Ordering::Release);
    result
}

/// CLOCK_TAI: CLOCK_REALTIME and the seconds that ADJ_TAI set. A writer holds
/// the lock throughout, so both are of one moment: no leap second falls
/// between them.
pub fn get_tai_ns() -> (i64, i64) {
    let clock = DISCIPLINE.lock();
    let (seconds, nanos) = get_real_time_ns();
    (seconds + i64::from(clock.tai), nanos)
}

pub fn set_real_time_ns(secs: i64, nanos: i64) {
    let _ = update_wall(|clock, mono| {
        clock.set(i128::from(secs) * 1_000_000_000 + i128::from(nanos), mono);
        Ok(())
    });
}

/// adjtimex(2) for `sys_adjtimex`: the clock's state, TIME_OK to TIME_ERROR.
/// After an error nothing has changed, so the thread that a leap second needs is
/// there before the clock changes.
pub fn adjtimex(tx: &mut [i64; 26], root: bool) -> Result<i64, u64> {
    if !discipline::changes(tx) {
        let (mut clock, now) = read_wall();
        return clock.adjust(tx, root, now);
    }
    let service = if root && discipline::asks_leap(tx) { Some(leap_thread()?) } else { None };
    let state = update_wall(|clock, now| clock.adjust(tx, root, now))?;
    if let Some(service) = service {
        kthread::kthread_unpark(&service);
    }
    Ok(state)
}

/// The thread of `leap_service`, which the first call that asks for a leap second starts.
fn leap_thread() -> Result<KthreadHandle, u64> {
    static THREAD: spin::Once<crate::sync::SleepLock<Option<KthreadHandle>>> = spin::Once::new();
    let mut thread = THREAD.call_once(|| crate::sync::SleepLock::new(None)).lock();
    if let Some(running) = &*thread {
        return Ok(running.clone());
    }
    let started = kthread::kthread_run(leap_service, "leap-second")
        .map_err(|_| crate::syscall::errno::ENOMEM as u64)?;
    *thread = Some(started.clone());
    Ok(started)
}

/// Inserts and deletes leap seconds, at the end of each UTC day for as long as
/// STA_INS or STA_DEL is set, and is parked while neither is. It looks every second,
/// because the clock can be set or change its rate meanwhile.
fn leap_service() {
    loop {
        let (stepped, left) = update_wall(|clock, now| Ok(clock.leap(now))).unwrap_or((false, None));
        if stepped {
            crate::syscall::sleep::realtime_changed();
        }
        match left {
            Some(left) => {
                // It fails only without a thread context, which this thread has.
                let _ = crate::drivers::watchdog_round::wait((left / 1_000_000 + 1).min(1000));
            }
            None => kthread::kthread_park_if(|| !read_wall().0.leaps()),
        }
    }
}
