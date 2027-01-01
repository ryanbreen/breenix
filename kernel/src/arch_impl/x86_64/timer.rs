//! x86_64 timer operations using TSC.
//!
//! Implements the TimerOps trait using the Time Stamp Counter (TSC).
//! This module provides all x86_64-specific timer functionality including
//! TSC reading and PIT-based calibration.
//!
//! Note: This is part of the complete HAL API. Helper functions for TSC
//! operations are defined for API completeness.

#![allow(dead_code)] // HAL module - complete API for x86_64 timer operations

use super::tsc_rate::{Interval, PERIOD_TICKS, PIT_HZ};
use crate::arch_impl::traits::TimerOps;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Cached TSC frequency in Hz (set during calibration).
static TSC_FREQUENCY_HZ: AtomicU64 = AtomicU64::new(0);

/// Whether TSC calibration has completed.
static TSC_CALIBRATED: AtomicBool = AtomicBool::new(false);

/// TSC value at the moment we started tracking time.
static TSC_BASE: AtomicU64 = AtomicU64::new(0);

// PIT (Programmable Interval Timer) ports for calibration
const PIT_CHANNEL2_PORT: u16 = 0x42;
const PIT_COMMAND_PORT: u16 = 0x43;
const PIT_GATE_PORT: u16 = 0x61;

/// x86_64 timer operations implementation.
pub struct X86Timer;

impl TimerOps for X86Timer {
    fn request_wakeup(deadline_ns: u64) -> bool {
        super::apic::request_wakeup(deadline_ns)
    }

    fn wake_scheduler(deadline_ns: u64) {
        super::apic::wake_scheduler(deadline_ns);
    }
    #[inline(always)]
    fn read_timestamp() -> u64 {
        rdtsc()
    }

    fn frequency_hz() -> Option<u64> {
        let freq = TSC_FREQUENCY_HZ.load(Ordering::Relaxed);
        if freq == 0 {
            None
        } else {
            Some(freq)
        }
    }

    fn ticks_to_nanos(ticks: u64) -> u64 {
        let freq = TSC_FREQUENCY_HZ.load(Ordering::Relaxed);
        if freq == 0 {
            // Fallback: assume 1 GHz if not calibrated
            ticks
        } else {
            // ticks * 1_000_000_000 / freq
            // Use 128-bit math to avoid overflow
            let nanos = (ticks as u128 * 1_000_000_000) / freq as u128;
            nanos as u64
        }
    }
}

/// Read the Time Stamp Counter.
#[inline(always)]
pub fn rdtsc() -> u64 {
    let low: u32;
    let high: u32;
    unsafe {
        asm!(
            "rdtsc",
            out("eax") low,
            out("edx") high,
            options(nostack, nomem, preserves_flags)
        );
    }
    ((high as u64) << 32) | (low as u64)
}

/// Read TSC with a preceding LFENCE for serialization.
/// Use this when you need a precise timestamp that doesn't
/// reorder with surrounding instructions.
#[inline(always)]
pub fn rdtsc_serialized() -> u64 {
    let low: u32;
    let high: u32;
    unsafe {
        asm!(
            "lfence",
            "rdtsc",
            out("eax") low,
            out("edx") high,
            options(nostack, nomem, preserves_flags)
        );
    }
    ((high as u64) << 32) | (low as u64)
}

/// Helper: write to an I/O port (x86-specific).
#[inline(always)]
unsafe fn outb(port: u16, value: u8) {
    asm!(
        "out dx, al",
        in("dx") port,
        in("al") value,
        options(nostack, preserves_flags)
    );
}

/// Helper: read from an I/O port (x86-specific).
#[inline(always)]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    asm!(
        "in al, dx",
        out("al") value,
        in("dx") port,
        options(nostack, preserves_flags)
    );
    value
}

/// Calibrate TSC frequency using the PIT as a reference.
///
/// This function uses the PIT's known frequency to measure how many
/// TSC cycles occur in a fixed time period, allowing us to calculate
/// the TSC frequency.
///
/// Must be called after PIT is initialized but before interrupts are enabled.
pub fn calibrate() {
    // Under KVM the host's own TSC rate is read, not measured: a measurement
    // the host interrupts by stopping this vCPU across an edge has been left
    // 0.1 to 0.6% off, past the 1000 ppm the time suite allows (#1495).
    if let Some(frequency_hz) = kvmclock_tsc_hz() {
        TSC_FREQUENCY_HZ.store(frequency_hz, Ordering::SeqCst);
        TSC_BASE.store(rdtsc_serialized(), Ordering::SeqCst);
        TSC_CALIBRATED.store(true, Ordering::SeqCst);
        log::info!(
            "TSC calibration complete: {} MHz ({} Hz), from the KVM paravirtual clock",
            frequency_hz / 1_000_000,
            frequency_hz
        );
        begin_correction("KVM");
        log::info!("HAL_TIMER_CALIBRATED: TSC calibration via HAL complete");
        return;
    }

    log::info!("Calibrating TSC frequency using PIT...");

    let mut seen = [Interval::default(); EDGES - 1];
    let Some(measured) = by_pit(&mut seen) else {
        return go_on_roughly(&seen);
    };
    let measured_hz = measured.hz;

    // The rate the processor states (CPUID 15H/16H) is taken when the PIT
    // measurement agrees with it; otherwise the measurement is the rate.
    let stated = super::tsc_rate::stated(cpuid_leaves());
    let chosen = super::tsc_rate::choose(measured_hz, stated);
    let frequency_hz = chosen.hz;

    TSC_FREQUENCY_HZ.store(frequency_hz, Ordering::SeqCst);
    TSC_BASE.store(measured.first, Ordering::SeqCst);
    TSC_CALIBRATED.store(true, Ordering::SeqCst);

    log::info!(
        "TSC calibration complete: {} MHz ({} Hz)",
        frequency_hz / 1_000_000,
        frequency_hz
    );
    log::info!(
        "TSC cycles over {} PIT periods ({} ms): {} (within {})",
        measured.periods,
        measured.periods * u64::from(PERIOD_TICKS) * 1000 / PIT_HZ,
        measured.cycles,
        measured.width
    );
    match stated {
        Some(stated) => log::info!(
            "[tsc] pit={} Hz {}={} Hz apart={} ppm using={}",
            measured_hz,
            stated.source,
            stated.hz,
            super::tsc_rate::ppm_apart(stated.hz, measured_hz),
            chosen.source
        ),
        None => log::info!("[tsc] pit={} Hz cpuid=none using={}", measured_hz, chosen.source),
    }
    if let Some((port, wide)) = super::platform::pm_timer().filter(|_| !crate::drivers::fw_cfg::present()) {
        log_pm_timer(port, wide, measured_hz, frequency_hz);
    }

    // HAL boot stage marker - proves HAL timer operations are working
    log::info!("HAL_TIMER_CALIBRATED: TSC calibration via HAL complete");
}

/// What the PIT gave: the rate, the first edge, and the periods and cycles from there.
struct PitRate {
    hz: u64,
    first: u64,
    periods: u64,
    cycles: u64,
    /// What the cycles are unsure by.
    width: u64,
}

/// Measure the TSC's rate by the PIT. None when it could not be seen well enough, and then
/// `seen` has the best of what was.
fn by_pit(seen: &mut [Interval; EDGES - 1]) -> Option<PitRate> {
    // PIT channel 2 runs as a square wave of ~50 ms periods, and the TSC times
    // its rising edges. An edge is seen between the last poll that read OUT low
    // and the first that read it high; a port access is a VM exit of tens of
    // microseconds on the x86 gate, so one edge is known to within one poll.
    // Timing whole periods between two edges found the same way cancels the
    // exit's own latency, and spreading the edges five or six periods apart
    // divides the remaining error by the span: a single 50 ms countdown timed
    // from its starting write left the kernel up to 1100 ppm off the host.
    const MIN_PERIODS: usize = 5;
    // Collections refused for a polling gap before calibration gives up.
    const ATTEMPTS: u32 = 8;

    // The edges are counted, not the periods between them, so the collection
    // is only usable if no rising edge went unseen. OUT stays low for half a
    // period, and an edge is missed only when no poll falls inside that low
    // half, so an interval that hides an edge holds a gap over half a period.
    // Requiring the longest gap after the first edge to stay under a quarter
    // of the shortest interval therefore refuses any collection in which one
    // interval missed an edge while another did not, and any in which every
    // interval missed exactly one; it cannot see every interval missing two
    // or more. A refused collection, whose virtual CPU was descheduled for a
    // long gap, is taken again.
    let mut attempt = 0;
    let edges = loop {
        attempt += 1;
        let Some((edges, max_gap)) = (unsafe { pit_rising_edges(PERIOD_TICKS) }) else {
            log::warn!("TSC calibration observed no PIT channel 2 square wave");
            return None;
        };
        let intervals = edges.windows(2).map(|pair| Interval {
            cycles: pair[1].at - pair[0].at,
            gap: pair[1].gap,
            width: pair[0].width + pair[1].width,
        });
        let shortest = intervals.clone().map(|interval| interval.cycles).min().unwrap_or(0);
        if max_gap.saturating_mul(4) < shortest {
            break edges;
        }
        log::warn!(
            "TSC calibration attempt {} refused: a {}-cycle gap between PIT polls could hide an edge (shortest interval {})",
            attempt,
            max_gap,
            shortest
        );
        // The collection with the best interval is what a rough rate comes from.
        let mark = |interval: &Interval| (interval.gap.saturating_mul(4) >= interval.cycles, interval.width);
        if attempt == 1 || intervals.clone().map(|i| mark(&i)).min() < seen.iter().map(mark).min() {
            seen.iter_mut().zip(intervals).for_each(|(seen, interval)| *seen = interval);
        }
        if attempt == ATTEMPTS {
            log::warn!("TSC calibration could not observe every PIT edge in {} attempts", ATTEMPTS);
            return None;
        }
    };

    // The two edges at least MIN_PERIODS apart whose times are known most
    // tightly: a virtual CPU descheduled across an edge widens that edge.
    let mut best = (0, MIN_PERIODS);
    for first in 0..edges.len() {
        for last in first + MIN_PERIODS..edges.len() {
            let width = edges[first].width + edges[last].width;
            if width < edges[best.0].width + edges[best.1].width {
                best = (first, last);
            }
        }
    }
    let (first, last) = (edges[best.0], edges[best.1]);
    let periods = (best.1 - best.0) as u64;
    let cycles = last.at - first.at;
    Some(PitRate {
        hz: cycles * PIT_HZ / (periods * u64::from(PERIOD_TICKS)),
        first: first.at,
        periods,
        cycles,
        width: first.width + last.width,
    })
}

/// The PIT could not be watched: go on with the best rate there is, which `correct_rate`
/// corrects before anything keeps it. A clock that runs a little wrong for a moment is better
/// than a machine that does not start.
fn go_on_roughly(seen: &[Interval]) {
    let rate = super::tsc_rate::rough(seen, super::tsc_rate::stated(cpuid_leaves()));
    TSC_FREQUENCY_HZ.store(rate.hz, Ordering::SeqCst);
    TSC_BASE.store(rdtsc_serialized(), Ordering::SeqCst);
    TSC_CALIBRATED.store(true, Ordering::SeqCst);
    begin_correction(ROUGH);
    log::warn!("[tsc] {} Hz for now, a rough rate, using={}", rate.hz, rate.source);
    log::info!("HAL_TIMER_CALIBRATED: TSC calibration via HAL complete");
}

/// The features that KVM offers this machine (CPUID leaf 0x40000001, EAX), 0
/// where it is no KVM guest.
pub(super) fn kvm_features() -> u32 {
    use core::arch::x86_64::__cpuid;
    // CPUID 0x40000000 names the hypervisor: "KVMKVMKVM\0\0\0".
    // SAFETY: CPUID is available on every x86_64 processor.
    let signature = unsafe { __cpuid(0x4000_0000) };
    if [signature.ebx, signature.ecx, signature.edx] != [0x4b4d_564b, 0x564b_4d56, 0x0000_004d]
        || signature.eax < 0x4000_0001
    {
        return 0;
    }
    // SAFETY: as above; the leaf exists, since the maximum leaf covers it.
    unsafe { __cpuid(0x4000_0001) }.eax
}

/// The TSC frequency, in Hz, that KVM's paravirtual clock reports when this
/// kernel runs as a KVM guest offering one: the rate the host calibrated and
/// converts this vCPU's TSC with, which Linux also takes for a KVM guest's
/// TSC rate. None elsewhere, or when the host never fills the structure.
fn kvmclock_tsc_hz() -> Option<u64> {
    use x86_64::registers::model_specific::Msr;

    let features = kvm_features();
    let msr = if features & (1 << 3) != 0 {
        0x4b56_4d01 // MSR_KVM_SYSTEM_TIME_NEW (KVM_FEATURE_CLOCKSOURCE2)
    } else if features & 1 != 0 {
        0x12 // MSR_KVM_SYSTEM_TIME (KVM_FEATURE_CLOCKSOURCE)
    } else {
        return None;
    };

    // The host fills a struct pvclock_vcpu_time_info at the physical address
    // the MSR names: version (u32) at 0, tsc_to_system_mul (u32) at 24 and
    // tsc_shift (i8) at 28. A version that is odd, or that changes across the
    // read, is an update in progress.
    let frame = crate::memory::frame_allocator::allocate_frame()?;
    let physical = frame.start_address().as_u64();
    let info = (crate::memory::physical_memory_offset().as_u64() + physical) as *mut u8;
    let mut register = Msr::new(msr);
    // SAFETY: `info` maps the frame just allocated, which nothing else uses,
    // and enabling the clock only makes the host write that frame.
    unsafe {
        core::ptr::write_bytes(info, 0, 32);
        register.write(physical | 1);
    }
    let mut frequency_hz = None;
    for _ in 0..1000 {
        // SAFETY: as above; the reads are of the frame's first 32 bytes.
        let (version, mul, shift, again) = unsafe {
            let version = core::ptr::read_volatile(info as *const u32);
            core::sync::atomic::fence(Ordering::Acquire);
            let mul = core::ptr::read_volatile(info.add(24) as *const u32);
            let shift = core::ptr::read_volatile(info.add(28) as *const i8);
            core::sync::atomic::fence(Ordering::Acquire);
            (version, mul, shift, core::ptr::read_volatile(info as *const u32))
        };
        if version != 0 && version & 1 == 0 && version == again && mul != 0 {
            // ns = ((tsc shifted by tsc_shift) * mul) >> 32.
            let mut hz = (1_000_000_000u128 << 32) / u128::from(mul);
            if shift < 0 {
                hz <<= u32::from(shift.unsigned_abs());
            } else {
                hz >>= u32::from(shift.unsigned_abs());
            }
            frequency_hz = u64::try_from(hz).ok();
            break;
        }
        core::hint::spin_loop();
    }
    // SAFETY: disabling the clock stops the host's writes to the frame before
    // it is freed.
    unsafe { register.write(0) };
    crate::memory::frame_allocator::deallocate_frame(frame);
    frequency_hz
}

/// CPUID leaves 0, 15H and 16H as `tsc_rate` reads them.
fn cpuid_leaves() -> super::tsc_rate::Leaves {
    use core::arch::x86_64::__cpuid;
    // SAFETY: leaf 0 is architectural on x86-64, and each further leaf is read
    // only when leaf 0 says the processor implements it.
    unsafe {
        let max_leaf = __cpuid(0).eax;
        let (ratio_denominator, ratio_numerator, crystal_hz) = if max_leaf >= 0x15 {
            let leaf = __cpuid(0x15);
            (leaf.eax, leaf.ebx, leaf.ecx)
        } else {
            (0, 0, 0)
        };
        super::tsc_rate::Leaves {
            max_leaf,
            ratio_denominator,
            ratio_numerator,
            crystal_hz,
            base_mhz: if max_leaf >= 0x16 { __cpuid(0x16).eax } else { 0 },
        }
    }
}

/// Where the rate came from that `correct_rate` is to correct, and the PM timer then. A
/// rough rate cannot tell how often a 24-bit timer started over since, so it has none, and
/// `correct_rate` starts anew.
static CORRECTION: spin::Once<(&str, Option<super::tsc_rate::PmReading>)> = spin::Once::new();
const ROUGH: &str = "a rough";

fn begin_correction(source: &'static str) {
    CORRECTION.call_once(|| (source, if source == ROUGH { None } else { pm_now() }));
}

fn pm_now() -> Option<super::tsc_rate::PmReading> {
    // SAFETY: the FADT names the port as the PM timer's.
    super::platform::pm_timer().map(|(port, wide)| unsafe { pm_reading(port, wide) })
}

/// The rate that KVM reports is the host's nominal one, in whole kHz, and the counter can run
/// tens of ppm off it, seconds in a day. The PM timer follows the host's clock, so the time
/// since `calibrate` on it gives the true rate. The clock goes on from where it is.
///
/// A rough rate is corrected the same way, however far off it is, and by the PIT, watched once
/// more, on a machine without a PM timer that counts.
///
/// It runs once, on one CPU with interrupts off, before anything keeps the rate: the scheduler's
/// tick, the LAPIC timer, and the page that programs read the clock from.
pub fn correct_rate() {
    use super::tsc_rate::{by_pm_timer, correct, pm_span, ppm_apart};
    let Some(&(source, start)) = CORRECTION.get() else { return };
    let reported = frequency_hz();
    let measured = start.or_else(pm_now).zip(super::platform::pm_timer()).and_then(|(start, (port, wide))| {
        let enough = start.at + pm_span(start, reported);
        while rdtsc() < enough {
            core::hint::spin_loop();
        }
        // SAFETY: the FADT names the port as the PM timer's.
        let end = unsafe { pm_reading(port, wide) };
        let measured = by_pm_timer(start, end, wide, reported);
        if measured.is_none() {
            log::info!("[tsc] pm_timer did not count");
        }
        measured.map(|measured| (measured, (end.at - start.at) / (reported / 1000)))
    });
    let rate = match measured {
        Some((measured, ms)) => {
            let rate = if source == ROUGH { measured.hz } else { correct(reported, measured) };
            log::info!(
                "[tsc] pm_timer={} Hz over {} ms (within {} ppm) apart={} ppm from {} rate using={}",
                measured.hz,
                ms,
                measured.within_ppm,
                ppm_apart(measured.hz, reported),
                source,
                if rate == reported { source } else { "pm_timer" }
            );
            rate
        }
        None if source == ROUGH => match by_pit(&mut [Interval::default(); EDGES - 1]) {
            Some(measured) => {
                log::info!("[tsc] pit={} Hz apart={} ppm from a rough rate using=pit", measured.hz,
                    ppm_apart(measured.hz, reported));
                measured.hz
            }
            None => {
                log::warn!("[tsc] the rate stays rough: the time of day may drift");
                return;
            }
        },
        None => return,
    };
    let now = rdtsc_serialized();
    let elapsed = now - TSC_BASE.load(Ordering::SeqCst);
    let elapsed = (u128::from(elapsed) * u128::from(rate) / u128::from(reported)) as u64;
    TSC_BASE.store(now - elapsed, Ordering::SeqCst);
    TSC_FREQUENCY_HZ.store(rate, Ordering::SeqCst);
}

/// Say how far the rate in use is from the one that the PM timer gives over 50 ms.
fn log_pm_timer(port: u16, wide: bool, measured_hz: u64, in_use_hz: u64) {
    // SAFETY: the FADT names the port as the PM timer's.
    let start = unsafe { pm_reading(port, wide) };
    while rdtsc() < start.at + measured_hz / 20 {
        core::hint::spin_loop();
    }
    // SAFETY: as above.
    let end = unsafe { pm_reading(port, wide) };
    match super::tsc_rate::by_pm_timer(start, end, wide, measured_hz) {
        Some(by_pm) => log::info!(
            "[tsc] pm_timer={} Hz (within {} ppm) apart={} ppm from the rate in use",
            by_pm.hz,
            by_pm.within_ppm,
            super::tsc_rate::ppm_apart(by_pm.hz, in_use_hz)
        ),
        None => log::info!("[tsc] pm_timer did not count"),
    }
}

/// Read the PM timer at `port` between two reads of the TSC. A read is an exit to the host in a
/// virtual machine, so the quickest of 32 is taken.
unsafe fn pm_reading(port: u16, wide: bool) -> super::tsc_rate::PmReading {
    let mask: u32 = if wide { u32::MAX } else { 0x00ff_ffff };
    let mut timer = x86_64::instructions::port::Port::<u32>::new(port);
    let mut best = super::tsc_rate::PmReading { count: 0, at: 0, width: u64::MAX };
    for _ in 0..32 {
        let before = rdtsc_serialized();
        let count = timer.read() & mask;
        let width = rdtsc_serialized() - before;
        if width < best.width {
            best = super::tsc_rate::PmReading { count, at: before + width / 2, width };
        }
    }
    best
}

/// The edges of one collection.
const EDGES: usize = 7;

/// A rising edge of PIT channel 2's OUT, timed by the TSC.
#[derive(Clone, Copy, Default)]
struct PitEdge {
    /// Middle of the poll in which OUT rose.
    at: u64,
    /// TSC cycles between the reads either side of the edge.
    width: u64,
    /// The longest time between two polls since the edge before it.
    gap: u64,
}

/// Run PIT channel 2 as a square wave of `period` ticks and time its first
/// `EDGES` rising edges, with the longest TSC gap between consecutive polls from
/// the first edge on, or `None` when OUT stopped toggling.
unsafe fn pit_rising_edges(period: u16) -> Option<([PitEdge; EDGES], u64)> {
    // Bounds the wait for one edge far above a period's worth of polls, so a
    // PIT that never toggles fails calibration instead of hanging the boot.
    const POLLS_PER_EDGE: u64 = 50_000_000;

    // Save original gate state
    let orig_gate = inb(PIT_GATE_PORT);

    // Disable speaker, enable PIT channel 2 gate
    // Bit 0: Gate for channel 2 (1 = enable counting)
    // Bit 1: Speaker data enable (0 = disable speaker)
    outb(PIT_GATE_PORT, (orig_gate & 0xFC) | 0x01);

    // 0xB6 = channel 2, lobyte/hibyte, mode 3 (square wave), binary
    outb(PIT_COMMAND_PORT, 0xB6);
    outb(PIT_CHANNEL2_PORT, (period & 0xFF) as u8);
    outb(PIT_CHANNEL2_PORT, (period >> 8) as u8);

    // Bit 5 of port 0x61 is channel 2's OUT.
    let mut edges = [PitEdge::default(); EDGES];
    let mut found = 0;
    let mut was_high = inb(PIT_GATE_PORT) & 0x20 != 0;
    let mut last = rdtsc_serialized();
    let mut polls = 0u64;
    let mut max_gap = 0u64;
    let mut gap = 0u64;
    while found < edges.len() && polls < POLLS_PER_EDGE {
        let high = inb(PIT_GATE_PORT) & 0x20 != 0;
        let at = rdtsc_serialized();
        if found > 0 {
            max_gap = max_gap.max(at - last);
        }
        gap = gap.max(at - last);
        if high && !was_high {
            edges[found] = PitEdge { at: last + (at - last) / 2, width: at - last, gap };
            gap = at - last;
            found += 1;
            polls = 0;
        }
        was_high = high;
        last = at;
        polls += 1;
    }

    // Restore original gate state
    outb(PIT_GATE_PORT, orig_gate);

    (found == edges.len()).then_some((edges, max_gap))
}

/// Check if TSC has been calibrated.
#[inline]
pub fn is_calibrated() -> bool {
    TSC_CALIBRATED.load(Ordering::SeqCst)
}

/// Set the TSC frequency (called during calibration).
pub fn set_tsc_frequency(freq_hz: u64) {
    TSC_FREQUENCY_HZ.store(freq_hz, Ordering::Relaxed);
}

/// Get the TSC frequency in Hz, or None if not yet calibrated.
pub fn get_tsc_frequency() -> Option<u64> {
    X86Timer::frequency_hz()
}

/// Get the TSC frequency in Hz directly.
#[inline]
pub fn frequency_hz() -> u64 {
    TSC_FREQUENCY_HZ.load(Ordering::SeqCst)
}

pub(crate) fn user_clock_calibration() -> Option<(u64, u64)> {
    use core::arch::x86_64::__cpuid;

    // Intel SDM vol. 3, Time Stamp Counter: invariant TSC is enumerated
    // by CPUID.80000007H:EDX[8].
    let invariant = unsafe {
        __cpuid(0x8000_0000).eax >= 0x8000_0007
            && __cpuid(0x8000_0007).edx & (1 << 8) != 0
    };
    (is_calibrated() && invariant).then(|| (frequency_hz(), TSC_BASE.load(Ordering::Relaxed)))
}

/// Calculate nanoseconds from TSC ticks.
#[inline(always)]
pub fn tsc_to_nanos(ticks: u64) -> u64 {
    X86Timer::ticks_to_nanos(ticks)
}

/// Get the current time in nanoseconds since TSC base was established.
///
/// This provides nanosecond-precision monotonic time based on TSC.
/// Returns None if TSC hasn't been calibrated yet.
#[inline]
pub fn nanoseconds_since_base() -> Option<u64> {
    nanoseconds_at_tsc(rdtsc())
}

/// Convert a captured counter value using the calibrated monotonic epoch.
pub(crate) fn nanoseconds_at_tsc(current: u64) -> Option<u64> {
    if !is_calibrated() {
        return None;
    }

    let freq = TSC_FREQUENCY_HZ.load(Ordering::Relaxed);
    if freq == 0 {
        return None;
    }

    let base = TSC_BASE.load(Ordering::Relaxed);
    let elapsed = current.saturating_sub(base);

    // Convert cycles to nanoseconds: (cycles * 1_000_000_000) / frequency
    // To avoid overflow, we split this calculation
    let seconds = elapsed / freq;
    let remainder_cycles = elapsed % freq;

    // For the remainder, use u128 for intermediate calculation
    let remainder_ns = ((remainder_cycles as u128) * 1_000_000_000) / (freq as u128);

    Some(seconds * 1_000_000_000 + remainder_ns as u64)
}

/// Get high-resolution monotonic time as (seconds, nanoseconds).
///
/// Returns None if TSC hasn't been calibrated.
#[inline]
pub fn monotonic_time() -> Option<(u64, u64)> {
    nanoseconds_since_base().map(|ns| {
        let secs = ns / 1_000_000_000;
        let nanos = ns % 1_000_000_000;
        (secs, nanos)
    })
}
