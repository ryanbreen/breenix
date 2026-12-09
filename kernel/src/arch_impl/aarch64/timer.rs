//! ARM64 Generic Timer (CNTVCT_EL0, CNTFRQ_EL0) operations.
//!
//! The ARM64 Generic Timer provides a high-resolution, architecturally-defined
//! timer that is available to all exception levels. Unlike x86 TSC which requires
//! calibration, CNTFRQ_EL0 provides the frequency directly (set by firmware).
//!
//! Key registers:
//! - CNTVCT_EL0: Virtual counter value (readable from EL0 once
//!   [`grant_el0_virtual_counter`] has run on the CPU)
//! - CNTFRQ_EL0: Counter frequency in Hz (read-only, set by firmware)
//! - CNTV_CTL_EL0: Virtual timer control (for timer interrupts)
//! - CNTV_CVAL_EL0: Virtual timer compare value
//! - CNTV_TVAL_EL0: Virtual timer value (countdown)

#![allow(dead_code)]

use crate::arch_impl::traits::TimerOps;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Conservative boot-time fallback when firmware reports CNTFRQ_EL0 as zero.
///
/// SMP bring-up uses this only to remain bounded and deliberately errs toward
/// shorter waits. Test-harness watchdogs fail closed instead of guessing.
pub const BOOT_COUNTER_FALLBACK_FREQUENCY_HZ: u64 = 1_000_000;

/// Convert a millisecond duration to counter ticks without overflowing.
#[inline(always)]
pub fn milliseconds_to_ticks(frequency_hz: u64, milliseconds: u64) -> u64 {
    (frequency_hz.saturating_mul(milliseconds) / 1_000).max(1)
}

/// Return a forward-only counter delta.
///
/// Architecturally CNTVCT is monotonic, but treating a backwards read as zero
/// prevents hypervisor migration skew from becoming an immediate huge timeout.
#[inline(always)]
pub fn elapsed_ticks(now: u64, start: u64) -> u64 {
    now.checked_sub(start).unwrap_or(0)
}

/// Cached counter frequency (read once at init, never changes)
static COUNTER_FREQ: AtomicU64 = AtomicU64::new(0);
/// Whether the timer has been initialized
static TIMER_INITIALIZED: AtomicBool = AtomicBool::new(false);
/// Base timestamp for monotonic time calculations
static BASE_TIMESTAMP: AtomicU64 = AtomicU64::new(0);
/// Fractional milliseconds per counter increment, with 64 fractional bits.
static MS_SCALE: AtomicU64 = AtomicU64::new(0);

pub struct Aarch64Timer;

impl TimerOps for Aarch64Timer {
    fn request_wakeup(deadline_ns: u64) -> bool {
        super::timer_interrupt::request_wakeup(deadline_ns)
    }
    #[inline]
    fn read_timestamp() -> u64 {
        read_cntvct()
    }

    #[inline]
    fn frequency_hz() -> Option<u64> {
        let freq = COUNTER_FREQ.load(Ordering::Relaxed);
        if freq > 0 {
            Some(freq)
        } else {
            // Not yet initialized, read directly
            let freq = read_cntfrq();
            if freq > 0 {
                Some(freq)
            } else {
                None
            }
        }
    }

    #[inline]
    fn ticks_to_nanos(ticks: u64) -> u64 {
        let freq = COUNTER_FREQ.load(Ordering::Relaxed);
        if freq == 0 {
            return 0;
        }
        counter_nanos(ticks, freq)
    }
}

/// Exact conversion using u64 quotient and remainder arithmetic.
/// CNTFRQ_EL0 has a 32-bit frequency field, so a remainder times 1e9 fits u64.
#[inline(always)]
fn counter_nanos(ticks: u64, frequency: u64) -> u64 {
    let seconds = ticks / frequency;
    let remainder = ticks % frequency;
    seconds * 1_000_000_000 + remainder * 1_000_000_000 / frequency
}

/// Read the virtual counter (CNTVCT_EL0)
///
/// This monotonically increasing counter is accessible from EL0 after
/// `grant_el0_virtual_counter` has run on that CPU.
#[inline(always)]
fn read_cntvct() -> u64 {
    let val: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntvct_el0", out(reg) val, options(nomem, nostack));
    }
    val
}

/// Read the counter frequency (CNTFRQ_EL0)
///
/// Returns the frequency in Hz. This is set by firmware and is read-only.
/// Typical values: 24 MHz (QEMU), 19.2 MHz (RPi4), 1 GHz (some platforms).
#[inline(always)]
fn read_cntfrq() -> u64 {
    let val: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) val, options(nomem, nostack));
    }
    val
}

// =============================================================================
// x86_64-compatible timer API for time/tsc.rs
// These provide the same interface as arch_impl::x86_64::timer
// =============================================================================

/// Read timestamp counter (ARM64: CNTVCT_EL0)
///
/// Equivalent to x86 RDTSC instruction.
#[inline(always)]
pub fn rdtsc() -> u64 {
    read_cntvct()
}

/// Read timestamp counter with serialization (ARM64: ISB + CNTVCT_EL0)
///
/// ISB ensures all previous instructions complete before reading the counter,
/// similar to x86 RDTSCP or LFENCE+RDTSC.
#[inline(always)]
pub fn rdtsc_serialized() -> u64 {
    unsafe {
        // Instruction Synchronization Barrier ensures all previous instructions
        // have completed before we read the counter
        core::arch::asm!("isb", options(nomem, nostack));
    }
    read_cntvct()
}

/// CNTKCTL_EL1 bits that give EL0 access to the timer registers.
const CNTKCTL_EL0PCTEN: u64 = 1 << 0;
const CNTKCTL_EL0VCTEN: u64 = 1 << 1;
const CNTKCTL_EL0VTEN: u64 = 1 << 8;
const CNTKCTL_EL0PTEN: u64 = 1 << 9;

/// Let EL0 read the virtual counter (CNTVCT_EL0, and with it CNTFRQ_EL0) on the
/// calling CPU, as Linux does, and nothing else: EL0 may not read the physical
/// counter or touch either timer. CNTKCTL_EL1 is per CPU and its reset value is
/// unknown, so every CPU runs this as it brings up its timer.
pub fn grant_el0_virtual_counter() {
    unsafe {
        let mut cntkctl: u64;
        core::arch::asm!("mrs {}, cntkctl_el1", out(reg) cntkctl, options(nomem, nostack));
        cntkctl &= !(CNTKCTL_EL0PCTEN | CNTKCTL_EL0VTEN | CNTKCTL_EL0PTEN);
        cntkctl |= CNTKCTL_EL0VCTEN;
        core::arch::asm!("msr cntkctl_el1, {}", "isb", in(reg) cntkctl, options(nomem, nostack));
    }
}

/// Initialize/calibrate the timer
///
/// Unlike x86 which requires PIT-based TSC calibration, ARM64's CNTFRQ_EL0
/// provides the frequency directly. We just cache it for performance.
pub fn calibrate() {
    let freq = read_cntfrq();
    assert!(freq > 1000, "Generic timer frequency must exceed 1 kHz");
    MS_SCALE.store(((1000u128 << 64) / u128::from(freq)) as u64, Ordering::Relaxed);
    COUNTER_FREQ.store(freq, Ordering::Relaxed);
    BASE_TIMESTAMP.store(read_cntvct(), Ordering::Relaxed);
    TIMER_INITIALIZED.store(true, Ordering::Release);
}

/// Check if timer is calibrated
#[inline]
pub fn is_calibrated() -> bool {
    TIMER_INITIALIZED.load(Ordering::Acquire)
}

pub(crate) fn user_clock_calibration() -> Option<(u64, u64)> {
    is_calibrated().then(|| (
        COUNTER_FREQ.load(Ordering::Relaxed),
        BASE_TIMESTAMP.load(Ordering::Relaxed),
    ))
}

/// Get timer frequency in Hz
#[inline]
pub fn frequency_hz() -> u64 {
    let freq = COUNTER_FREQ.load(Ordering::Relaxed);
    if freq > 0 {
        freq
    } else {
        // Not cached yet, read directly
        read_cntfrq()
    }
}

/// Whole milliseconds the counter has run since calibration, or `None`
/// before it. The timer interrupt keeps the kernel's tick to this, so the tick
/// measures the same time as the monotonic clock however late the interrupts
/// that advance it are delivered.
#[inline]
pub fn milliseconds_since_base() -> Option<u64> {
    if !is_calibrated() {
        return None;
    }
    let freq = COUNTER_FREQ.load(Ordering::Relaxed);
    if freq == 0 {
        return None;
    }
    let ticks = rdtsc_serialized().saturating_sub(BASE_TIMESTAMP.load(Ordering::Relaxed));
    // Flooring the scale can read at most one millisecond early over the
    // counter's entire u64 range; no software 128-bit divide on this path.
    Some(((u128::from(ticks) * u128::from(MS_SCALE.load(Ordering::Relaxed))) >> 64) as u64)
}

/// Get nanoseconds since base was established (calibrate() was called)
#[inline]
pub fn nanoseconds_since_base() -> Option<u64> {
    if !is_calibrated() {
        return None;
    }

    let freq = COUNTER_FREQ.load(Ordering::Relaxed);
    if freq == 0 {
        return None;
    }

    let base = BASE_TIMESTAMP.load(Ordering::Relaxed);
    let now = read_cntvct();
    let ticks = now.saturating_sub(base);

    Some(counter_nanos(ticks, freq))
}

/// Get monotonic time as (seconds, nanoseconds) tuple
///
/// Matches the x86_64 API for compatibility with time/tsc.rs
#[inline]
pub fn monotonic_time() -> Option<(u64, u64)> {
    nanoseconds_since_base().map(|ns| (ns / 1_000_000_000, ns % 1_000_000_000))
}

// =============================================================================
// Timer interrupt support (for future use)
// =============================================================================

/// Arm the virtual timer to fire after `ticks` counter increments
pub fn arm_timer(ticks: u64) {
    unsafe {
        // Set countdown value
        core::arch::asm!("msr cntv_tval_el0, {}", in(reg) ticks, options(nomem, nostack));
        // Enable timer (bit 0 = ENABLE, bit 1 = IMASK - we want interrupts)
        core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
    }
    super::irq_mask_account::armed(ticks);
    sync_parallels_vtimer_after_arm();
}

#[inline(always)]
fn sync_parallels_vtimer_after_arm() {
    if !crate::platform_config::is_parallels() {
        return;
    }

    // Parallels/HVF only observes the re-armed virtual timer reliably after a
    // VM exit. A single GICD_CTLR MMIO read provides that exit without polling
    // any device status or changing interrupt state.
    unsafe {
        const HHDM_BASE: usize = 0xFFFF_0000_0000_0000;
        let gicd_base = crate::platform_config::gicd_base_phys() as usize;
        let addr = (HHDM_BASE + gicd_base) as *const u32;
        core::ptr::read_volatile(addr);
    }
}

/// Disable the virtual timer
#[allow(dead_code)]
pub fn disarm_timer() {
    unsafe {
        // Disable timer (clear ENABLE bit)
        core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 0u64, options(nomem, nostack));
    }
}

/// Check if timer interrupt is pending
#[allow(dead_code)]
pub fn timer_pending() -> bool {
    let ctl: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) ctl, options(nomem, nostack));
    }
    // Bit 2 (ISTATUS) indicates interrupt condition met
    (ctl & (1 << 2)) != 0
}
