//! Public façade for time-related facilities.
//!
//! Time sources (in order of precision):
//! - TSC: Nanosecond precision (calibrated against PIT at boot)
//! - PIT: Millisecond precision (1000 Hz interrupt-driven)
//! - RTC: Second precision (CMOS real-time clock)

use core::sync::atomic::{AtomicI64, AtomicU64, Ordering};

#[cfg(target_arch = "aarch64")]
pub mod firmware_rtc;
pub mod rtc;
pub mod rtc_alarm;
#[path = "../../../libs/libbreenix/src/clock_slew.rs"]
mod slew;
mod discipline;
use discipline::Discipline;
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

    // Initialize PIT for periodic interrupts (channel 0)
    timer::init();
    user_clock::init();
}

#[cfg(not(target_arch = "x86_64"))]
pub fn init() {
    timer::init();
}

/// Publish the user clock after the boot RTC and counter are ready.
#[cfg(target_arch = "aarch64")]
pub fn init_user_clock() {
    user_clock::init();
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

const NOMINAL: i64 = timer::MS_PER_TICK as i64 * 1000;
static FREQ: AtomicI64 = AtomicI64::new(0);
static TICK: AtomicI64 = AtomicI64::new(NOMINAL);
static RATE: AtomicI64 = AtomicI64::new(0);

fn update_wall(f: impl FnOnce(&mut Discipline, u64) -> Result<bool, u64>) -> Result<bool, u64> {
    crate::arch_without_interrupts(|| {
        let seq = loop {
            let seq = WALL_SEQUENCE.load(Ordering::Acquire);
            if seq & 1 == 0 && WALL_SEQUENCE.compare_exchange(
                seq, seq.wrapping_add(1), Ordering::AcqRel, Ordering::Relaxed).is_ok() { break seq; }
            core::hint::spin_loop();
        };
        core::sync::atomic::fence(Ordering::Release);
        let (seconds, nanos) = get_monotonic_time_ns();
        let mono = seconds.saturating_mul(1_000_000_000).saturating_add(nanos);
        let mut clock = Discipline::new(NOMINAL);
        clock.base_ns = i128::from(WALL_OFFSET_SECS.load(Ordering::Relaxed)) * 1_000_000_000
            + i128::from(WALL_OFFSET_NANOS.load(Ordering::Relaxed));
        clock.start = SLEW_START.load(Ordering::Relaxed);
        clock.delta = SLEW_DELTA.load(Ordering::Relaxed);
        clock.freq = FREQ.load(Ordering::Relaxed);
        clock.tick = TICK.load(Ordering::Relaxed);
        let result = f(&mut clock, mono);
        if result == Ok(true) {
            let secs = clock.base_ns.div_euclid(1_000_000_000) as i64;
            let nanos = clock.base_ns.rem_euclid(1_000_000_000) as u64;
            WALL_OFFSET_SECS.store(secs, Ordering::Relaxed);
            WALL_OFFSET_NANOS.store(nanos, Ordering::Relaxed);
            SLEW_START.store(clock.start, Ordering::Relaxed);
            SLEW_DELTA.store(clock.delta, Ordering::Relaxed);
            FREQ.store(clock.freq, Ordering::Relaxed);
            TICK.store(clock.tick, Ordering::Relaxed);
            RATE.store(clock.rate(), Ordering::Relaxed);
            user_clock::publish_wall(secs, nanos, clock.start, clock.delta, clock.rate());
        }
        WALL_SEQUENCE.store(seq.wrapping_add(2), Ordering::Release);
        result
    })
}

pub fn set_real_time_ns(secs: i64, nanos: i64) {
    let _ = update_wall(|clock, mono| {
        clock.base_ns = (i128::from(secs) - i128::from(rtc::get_boot_wall_time()))
            * 1_000_000_000 + i128::from(nanos) - i128::from(mono);
        clock.start = mono;
        clock.delta = 0;
        Ok(true)
    });
}

pub fn adjtimex(tx: &mut [i64; 26], root: bool) -> Result<bool, u64> {
    update_wall(|clock, now| {
        clock.adjust(tx, root, now)?;
        Ok(!matches!(tx[0] as u32, 0 | 0xa001))
    })
}
