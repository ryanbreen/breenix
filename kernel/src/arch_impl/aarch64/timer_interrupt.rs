//! ARM64 Timer Interrupt Handler
//!
//! This module provides the timer interrupt handler for ARM64, integrating
//! with the scheduler for preemptive multitasking.
//!
//! The ARM64 Generic Timer (CNTP_EL1 or CNTV_EL0) provides periodic interrupts.
//! Unlike x86_64 which uses the PIC/APIC, ARM64 uses the GIC (Generic Interrupt
//! Controller) to route timer interrupts.
//!
//! Timer Interrupt Flow:
//! 1. Timer fires (IRQ 27 = virtual timer PPI)
//! 2. GIC routes interrupt to handle_irq()
//! 3. handle_irq() calls timer_interrupt_handler()
//! 4. Handler updates time, checks quantum, sets need_resched
//! 5. On exception return, check need_resched and perform context switch if needed

use crate::task::scheduler;
use super::exception_frame::Aarch64ExceptionFrame;
use crate::arch_impl::traits::PerCpuOps;
use crate::tracing::providers::irq::trace_timer_tick;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Virtual timer interrupt ID (PPI 27) — used on QEMU/Parallels
pub const VIRT_TIMER_IRQ: u32 = 27;

/// Physical timer interrupt ID (PPI 30) — used on VMware Fusion
pub const PHYS_TIMER_IRQ: u32 = 30;

/// Get the active timer IRQ based on platform
pub fn timer_irq() -> u32 {
    if crate::platform_config::use_physical_timer() {
        PHYS_TIMER_IRQ
    } else {
        VIRT_TIMER_IRQ
    }
}

/// Time quantum in timer ticks (10 ticks = ~50ms at 200Hz)
const TIME_QUANTUM: u32 = 10;

/// Default timer ticks per interrupt (fallback for 24MHz clock)
/// This value is overwritten at init() with the dynamically calculated value
const DEFAULT_TICKS_PER_INTERRUPT: u64 = 24_000; // For 24MHz clock = ~1ms

/// Target timer frequency in Hz (1000 Hz = 1ms per interrupt)
const TARGET_TIMER_HZ: u64 = 1000;

/// Dynamically calculated ticks per interrupt based on actual timer frequency
/// Set during init() and used by the interrupt handler for consistent timing
pub static TICKS_PER_INTERRUPT: AtomicU64 = AtomicU64::new(DEFAULT_TICKS_PER_INTERRUPT);

/// `CPU_LAST_TICK` and `CPU_FIRST_TICK` before a CPU's first timer interrupt.
const NO_TICK_YET: u64 = u64::MAX;

/// Each CPU's global tick at its previous timer interrupt.
static CPU_LAST_TICK: [AtomicU64; crate::arch_impl::aarch64::constants::MAX_CPUS] =
    [const { AtomicU64::new(NO_TICK_YET) }; crate::arch_impl::aarch64::constants::MAX_CPUS];

/// Each CPU's global tick at its first timer interrupt, which its count in
/// /proc/breenix/stat starts at.
static CPU_FIRST_TICK: [AtomicU64; crate::arch_impl::aarch64::constants::MAX_CPUS] =
    [const { AtomicU64::new(NO_TICK_YET) }; crate::arch_impl::aarch64::constants::MAX_CPUS];

/// The global tick at which each CPU became idle and from which its idle time
/// has not yet been credited, or `NO_TICK_YET` while it is not idle, or
/// `CREDITING` while the CPU adds the stretch to its count.
static CPU_IDLE_SINCE: [AtomicU64; crate::arch_impl::aarch64::constants::MAX_CPUS] =
    [const { AtomicU64::new(NO_TICK_YET) }; crate::arch_impl::aarch64::constants::MAX_CPUS];

const CREDITING: u64 = u64::MAX - 1;

/// The global tick, first brought up to the counter.
fn tick_now() -> u64 {
    match super::timer::milliseconds_since_base() {
        Some(ms) => crate::time::timer::advance_ticks_to(ms),
        None => crate::time::get_ticks(),
    }
}

/// Credit `cpu` with the idle time from the start of its uncredited idle
/// stretch to `tick`, keeping the stretch open from `tick` when `still_idle`.
fn credit_idle(cpu: usize, tick: u64, still_idle: bool) {
    let next = if still_idle { tick } else { NO_TICK_YET };
    let since = CPU_IDLE_SINCE[cpu].swap(CREDITING, Ordering::Relaxed);
    // `cpu_idle_ticks` sees the mark if it sees the count.
    core::sync::atomic::fence(Ordering::Release);
    if since < CREDITING && tick > since {
        crate::tracing::providers::counters::IDLE_TICK_TOTAL.add_cpu(cpu, tick - since);
    }
    CPU_IDLE_SINCE[cpu].store(next, Ordering::Release);
}

/// Record that `cpu` has become idle or stopped being idle, so that its idle
/// time is the time between those changes rather than whatever state each of
/// its timer interrupts happens to find it in. Called by the scheduler on the
/// CPU itself, only when the CPU's idle flag changes.
pub fn note_cpu_idle_change(cpu: usize, idle: bool) {
    if cpu >= crate::arch_impl::aarch64::constants::MAX_CPUS {
        return;
    }
    #[cfg(feature = "profile")]
    crate::profile::idle_change(cpu, idle);
    let tick = tick_now();
    if idle {
        let _ = CPU_IDLE_SINCE[cpu].compare_exchange(
            NO_TICK_YET,
            tick,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    } else {
        credit_idle(cpu, tick, false);
    }
}

/// Ticks since `cpu`'s first timer interrupt.
pub fn cpu_elapsed_ticks(cpu: usize) -> u64 {
    match CPU_FIRST_TICK.get(cpu).map(|first| first.load(Ordering::Relaxed)) {
        None | Some(NO_TICK_YET) => 0,
        Some(first) => crate::time::get_ticks().saturating_sub(first) + 1,
    }
}

/// The ticks of `cpu_elapsed_ticks` that `cpu` was idle for: those credited, and
/// those of a stretch still open, which lasts for as long as the CPU sleeps.
/// Read again if `cpu` credited a stretch meanwhile.
pub fn cpu_idle_ticks(cpu: usize) -> u64 {
    let credited = || crate::tracing::providers::counters::IDLE_TICK_TOTAL.get_cpu(cpu);
    let Some(since) = CPU_IDLE_SINCE.get(cpu) else {
        return credited();
    };
    loop {
        let from = since.load(Ordering::Acquire);
        let ticks = credited();
        core::sync::atomic::fence(Ordering::Acquire);
        if from == CREDITING || since.load(Ordering::Relaxed) != from {
            core::hint::spin_loop();
            continue;
        }
        return match from {
            NO_TICK_YET => ticks,
            from => ticks + crate::time::get_ticks().saturating_sub(from),
        };
    }
}

/// Per-CPU time quantum counters.
/// Each CPU decrements its own quantum independently.
static CURRENT_QUANTUM: [AtomicU32; crate::arch_impl::aarch64::constants::MAX_CPUS] = [
    AtomicU32::new(TIME_QUANTUM),
    AtomicU32::new(TIME_QUANTUM),
    AtomicU32::new(TIME_QUANTUM),
    AtomicU32::new(TIME_QUANTUM),
    AtomicU32::new(TIME_QUANTUM),
    AtomicU32::new(TIME_QUANTUM),
    AtomicU32::new(TIME_QUANTUM),
    AtomicU32::new(TIME_QUANTUM),
];

/// Per-CPU SPSR_EL1 snapshot, updated every timer tick.
/// Index = CPU ID, value = SPSR_EL1 (saved PSTATE from before the interrupt).
/// Bits [9:6] contain the DAIF bits that were active when the CPU was interrupted.
pub static TIMER_TICK_DAIF: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Per-CPU tick counter, incremented every timer tick.
/// If CPU 0 stops receiving interrupts, its count will stall while others advance.
pub static TIMER_TICK_COUNT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Per-CPU idle loop iteration counter, incremented before each WFI.
/// If CPU 0 stops receiving timer interrupts but this counter advances,
/// it means CPU 0 IS in the idle loop and WFI returns (probably due to
/// non-timer interrupts) but the timer interrupt is not being delivered.
pub static IDLE_LOOP_COUNT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Per-CPU: hardware MPIDR Aff0 at last timer tick (index = software cpu_id).
/// Used to detect cpu_id() returning wrong values after per-CPU data corruption.
/// 0xDEAD = never updated.
pub static TIMER_TICK_HW_CPU: [AtomicU64; 8] = [const { AtomicU64::new(0xDEAD) }; 8];

/// Per-CPU: tick count indexed by HARDWARE cpu (MPIDR & 0xFF).
/// Compared against TIMER_TICK_COUNT (indexed by software cpu_id) to find misattribution.
pub static TIMER_TICK_HW_COUNT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Per-CPU CNTV_CTL_EL0 snapshot at last timer tick.
/// Index = CPU ID, value = CNTV_CTL_EL0 register.
/// Bit 0: ENABLE, Bit 1: IMASK, Bit 2: ISTATUS.
pub static TIMER_TICK_CNTV_CTL: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// CPU 0's CNTV_CVAL_EL0 after the last arm_timer call.
/// This is the absolute compare value — the counter value at which the timer
/// should fire next. If CNTVCT > CVAL, the timer has expired.
pub static CPU0_LAST_CVAL: AtomicU64 = AtomicU64::new(0);

/// CPU 0's CNTVCT_EL0 immediately after arm_timer set the new CVAL.
/// Comparing CVAL - CNTVCT_AT_ARM should yield ~TICKS_PER_INTERRUPT (24000).
pub static CPU0_LAST_CNTVCT: AtomicU64 = AtomicU64::new(0);

/// CPU 0's ELR_EL1 at the last timer tick — the interrupted PC.
/// Shows what CPU 0 was executing when the last timer interrupt fired.
/// After CPU 0 dies (no more timer ticks), this holds the last captured PC.
pub static CPU0_LAST_TIMER_ELR: AtomicU64 = AtomicU64::new(0);

/// CPU 0 breadcrumb ID — updated at key scheduler/context-switch points.
/// After CPU 0 dies, the value identifies exactly which function and stage
/// CPU 0 last executed before getting stuck.
///
/// Breadcrumb map:
///   1  = schedule_from_kernel() entry
///   2  = schedule_from_kernel() after disable_interrupts
///   3  = schedule_from_kernel() after lock acquisition
///   4  = schedule_from_kernel() after schedule_deferred_requeue
///   5  = schedule_from_kernel() after context switch (daifclr)
///   10 = check_need_resched_and_switch_arm64() entry
///   11 = check_need_resched_and_switch_arm64() after lock acquisition
///   12 = check_need_resched_and_switch_arm64() after scheduling decision
///   13 = check_need_resched_and_switch_arm64() performing context switch
///   14 = check_need_resched_and_switch_arm64() return
///   20 = with_scheduler() entry
///   21 = with_scheduler() after lock acquisition
///   22 = with_scheduler() after closure
///   23 = with_scheduler() after DAIF restore
///   50 = sys_fork_aarch64() entry
///   51 = sys_fork_aarch64() child created + spawned
///   100 = check_need_resched: before schedule_deferred_requeue
///   101 = check_need_resched: after schedule_deferred_requeue returns
///   102 = check_need_resched: before dispatch_thread_locked
///   103 = check_need_resched: after dispatch_thread_locked
///   104 = check_need_resched: before daifclr window
///   105 = check_need_resched: after daifclr window
///   106 = check_need_resched: before function return
///   107 = aarch64_enter_exception_frame: after frame SP switch
///   108 = aarch64_enter_exception_frame: after ELR/SPSR programmed
///   111 = aarch64_enter_exception_frame: after frame ELR load/normalize
///   112 = aarch64_enter_exception_frame: after frame ELR load
///   109 = aarch64_enter_exception_frame: after target SP pivot
///   110 = aarch64_enter_exception_frame: just before ERET
#[no_mangle]
pub static CPU0_BREADCRUMB_ID: AtomicU64 = AtomicU64::new(0);

/// CPU 0 CNTV_CTL_EL0 snapshot at each breadcrumb point.
/// After CPU 0 dies, shows the timer control register state at the last breadcrumb.
/// Bit 0: ENABLE, Bit 1: IMASK, Bit 2: ISTATUS.
#[no_mangle]
pub static CPU0_BREADCRUMB_CTL: AtomicU64 = AtomicU64::new(0);

/// CPU 0 SP snapshot at the last breadcrumb point.
/// For the exception-frame breadcrumbs, this is the exact frame pointer the
/// handoff path adopted before the next load/store in assembly.
#[no_mangle]
pub static CPU0_BREADCRUMB_SP: AtomicU64 = AtomicU64::new(0);

/// CPU 0 snapshot of the exception-frame ELR slot at the last breadcrumb point.
/// This is the raw value at `[sp + 248]` before `aarch64_enter_exception_frame`
/// programs `ELR_EL1`.
#[no_mangle]
pub static CPU0_BREADCRUMB_ELR_SLOT: AtomicU64 = AtomicU64::new(0);

/// CPU 0 dispatch diagnostics — set in the trampoline just before ERET.
/// After CPU 0 dies, these identify the thread and destination.
pub static CPU0_DISPATCH_TID: AtomicU64 = AtomicU64::new(0);
pub static CPU0_DISPATCH_ELR: AtomicU64 = AtomicU64::new(0);
pub static CPU0_DISPATCH_SPSR: AtomicU64 = AtomicU64::new(0);

/// Whether the timer is initialized
static TIMER_INITIALIZED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
struct FineDeadlines(core::cell::UnsafeCell<crate::time::deadlines::Deadlines>);
// Only the owning CPU accesses a slot, with local IRQs masked.
unsafe impl Sync for FineDeadlines {}
static FINE_DEADLINES: [FineDeadlines; super::constants::MAX_CPUS] =
    [const { FineDeadlines(core::cell::UnsafeCell::new(crate::time::deadlines::Deadlines::new())) }; super::constants::MAX_CPUS];

/// Check if the timer interrupt has been initialized (for AHCI wfi/wfe decision).
pub fn timer_is_running() -> bool {
    TIMER_INITIALIZED.load(core::sync::atomic::Ordering::Relaxed)
}

/// Total timer interrupt count (for frequency verification)
static TIMER_INTERRUPT_COUNT: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "boot_tests")]
static RESET_QUANTUM_CALL_COUNT: AtomicU64 = AtomicU64::new(0);

// ─── Soft Lockup Detector ────────────────────────────────────────────────────
//
// One CPU looks in each tick that finds a CPU with its tick on, whichever comes
// first (`look`). An idle CPU that stopped its tick is healthy, does not look,
// and is not woken to; while all of them sleep there is nothing to look for.
//
// Detects when no context switch, syscall, or boot-test coordinator heartbeat
// has occurred for LOCKUP_THRESHOLD_TICKS looks. When triggered, it frames one
// bounded BXCAP capture with lock-free raw_serial_str() banners. Fires once per
// stall and resets when one of those liveness signals resumes.

/// Threshold in looks, one a tick, before declaring a soft lockup.
const LOCKUP_THRESHOLD_TICKS: u64 = TARGET_TIMER_HZ * 5;

/// Looks so far: the watchdog's clock. It stands still while every CPU sleeps,
/// and one look after the whole machine was stopped says no more than that.
static WATCHDOG_LOOKS: AtomicU64 = AtomicU64::new(0);

/// The global tick of the last look.
static WATCHDOG_LOOKED_AT: AtomicU64 = AtomicU64::new(0);

/// Set while a CPU looks: one at a time.
static WATCHDOG_LOOKING: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// CPU 0 is judged every this many looks (~30 s).
const CPU0_WINDOW_LOOKS: u64 = TARGET_TIMER_HZ * 30;

/// Ticks without a sign of CPU 0, asleep or awake, after which it is not live.
const CPU0_QUIET_TICKS: u64 = 20;

/// Looks in the current window that found CPU 0 live.
static CPU0_LIVE_LOOKS: AtomicU64 = AtomicU64::new(0);

/// Last observed context switch count
static WATCHDOG_LAST_CTX_SWITCH: AtomicU64 = AtomicU64::new(0);

/// Last observed syscall count (tracks system liveness)
static WATCHDOG_LAST_SYSCALL: AtomicU64 = AtomicU64::new(0);

/// Boot-test coordinator heartbeat for bounded exit-kick cross-CPU waits.
#[cfg(feature = "boot_tests")]
static EXIT_KICK_GATE_WATCHDOG_HEARTBEAT: AtomicU64 = AtomicU64::new(0);

/// Last exit-kick coordinator heartbeat observed by the watchdog.
#[cfg(feature = "boot_tests")]
static WATCHDOG_LAST_EXIT_KICK_GATE_HEARTBEAT: AtomicU64 = AtomicU64::new(0);

/// The look at which a watchdog liveness signal was last observed.
static WATCHDOG_LAST_PROGRESS_TICK: AtomicU64 = AtomicU64::new(0);

/// Whether we've already reported a lockup (avoid spamming serial)
static WATCHDOG_REPORTED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Record that CPU 0 is actively supervising a bounded exit-kick wait.
///
/// The gate has its own worker-specific deadlines, so this heartbeat prevents
/// the system-wide soft-lockup detector from preempting its more actionable
/// verdict. This is a boot-test-only relaxed atomic increment: it adds no lock,
/// allocation, formatting, or I/O to either the caller or timer interrupt path.
#[cfg(feature = "boot_tests")]
#[inline(always)]
pub fn record_exit_kick_gate_watchdog_heartbeat() {
    EXIT_KICK_GATE_WATCHDOG_HEARTBEAT.fetch_add(1, Ordering::Relaxed);
}

/// Read the exit-kick coordinator heartbeat, for the `capture_lockup_oracle`
/// coordinator's own liveness sampling. It reads the counter the detector
/// reads; it does not write it, because a write would be a liveness signal that
/// suppresses the report the oracle exists to observe.
#[cfg(feature = "capture_lockup_oracle")]
pub fn exit_kick_gate_watchdog_heartbeat() -> u64 {
    EXIT_KICK_GATE_WATCHDOG_HEARTBEAT.load(Ordering::Relaxed)
}

/// Initialize the timer interrupt system
///
/// Sets up the virtual timer to fire periodically for scheduling.
pub fn init() {
    if TIMER_INITIALIZED.load(Ordering::Relaxed) {
        return;
    }
    super::timer::grant_el0_virtual_counter();

    // Get the timer frequency from hardware
    let freq = super::timer::frequency_hz();
    log::info!("ARM64 timer interrupt init: frequency = {} Hz", freq);

    // Calculate ticks per interrupt for target Hz scheduling rate
    // For 62.5 MHz clock: 62_500_000 / 200 = 312_500 ticks
    // For 24 MHz clock: 24_000_000 / 200 = 120_000 ticks
    let ticks_per_interrupt = if freq > 0 {
        freq / TARGET_TIMER_HZ
    } else {
        DEFAULT_TICKS_PER_INTERRUPT
    };

    // Store the calculated value for use in the interrupt handler
    TICKS_PER_INTERRUPT.store(ticks_per_interrupt, Ordering::Release);

    crate::serial_println!(
        "[timer] Timer configured for ~{} Hz ({} ticks per interrupt)",
        TARGET_TIMER_HZ,
        ticks_per_interrupt
    );

    // Enable the timer interrupt in the GIC
    use crate::arch_impl::aarch64::gic;
    use crate::arch_impl::traits::InterruptController;

    if crate::platform_config::is_vmware() {
        // VMware: enable BOTH virtual (PPI 27) and physical (PPI 30) timer PPIs
        // so we can discover which one actually fires
        gic::Gicv2::enable_irq(VIRT_TIMER_IRQ as u8);
        gic::Gicv2::enable_irq(PHYS_TIMER_IRQ as u8);

        // Arm BOTH timers using CVAL (absolute compare value)
        unsafe {
            // Virtual timer: read counter, set future CVAL, enable
            let vcnt: u64;
            core::arch::asm!("mrs {}, cntvct_el0", out(reg) vcnt, options(nomem, nostack));
            let vcval = vcnt.wrapping_add(ticks_per_interrupt);
            core::arch::asm!("msr cntv_cval_el0, {}", in(reg) vcval, options(nomem, nostack));
            core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
            // Physical timer: read counter, set future CVAL, enable
            let pcnt: u64;
            core::arch::asm!("mrs {}, cntpct_el0", out(reg) pcnt, options(nomem, nostack));
            let pcval = pcnt.wrapping_add(ticks_per_interrupt);
            core::arch::asm!("msr cntp_cval_el0, {}", in(reg) pcval, options(nomem, nostack));
            core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
        }
        crate::serial_println!(
            "[timer] VMware: armed BOTH virtual (PPI 27) and physical (PPI 30) timers"
        );

        // Read back timer state to verify writes took effect
        let (vctl, vtval, pctl, ptval): (u64, u64, u64, u64);
        unsafe {
            core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) vctl, options(nomem, nostack));
            core::arch::asm!("mrs {}, cntv_tval_el0", out(reg) vtval, options(nomem, nostack));
            core::arch::asm!("mrs {}, cntp_ctl_el0", out(reg) pctl, options(nomem, nostack));
            core::arch::asm!("mrs {}, cntp_tval_el0", out(reg) ptval, options(nomem, nostack));
        }
        crate::serial_println!(
            "[timer] CNTV_CTL={:#x} CNTV_TVAL={} CNTP_CTL={:#x} CNTP_TVAL={}",
            vctl,
            vtval as i64,
            pctl,
            ptval as i64
        );

        // Dump GIC state for diagnosis
        dump_gic_state();

        // Read DAIF to verify IRQs/FIQs are unmaskable
        let daif: u64;
        unsafe {
            core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack));
        }
        crate::serial_println!(
            "[timer] DAIF={:#x} (IRQ={} FIQ={})",
            daif,
            if daif & (1 << 7) != 0 {
                "MASKED"
            } else {
                "unmasked"
            },
            if daif & (1 << 6) != 0 {
                "MASKED"
            } else {
                "unmasked"
            }
        );

        if let Some(interface) = gic::system_register_cpu_interface() {
            let grpen1 = interface.group1_enable();
            let use_group0 = gic::use_group0();
            if let Some(grpen0) = interface.group0_enable() {
                crate::serial_println!(
                    "[timer] ICC_IGRPEN0={:#x} ICC_IGRPEN1={:#x} USE_GROUP0={} DS=1",
                    grpen0,
                    grpen1,
                    use_group0
                );
            } else {
                crate::serial_println!(
                    "[timer] ICC_IGRPEN1={:#x} USE_GROUP0={} DS=0 (IGRPEN0 inaccessible)",
                    grpen1,
                    use_group0
                );
            }
        }
    } else {
        // Non-VMware (Parallels, QEMU): use the selected timer only.
        //
        // CRITICAL: Set IMASK=1 before the first arm to establish HVF vtimer protocol.
        // On Apple HVF, the VMM tracks whether the guest has acknowledged timer
        // interrupts via the IMASK bit in CNTV_CTL. Linux's clockevents init always
        // writes CTL with IMASK set (shutdown state) before the first set_next_event.
        // Without this, HVF may not properly initialize vtimer tracking for this CPU,
        // causing PPI 27 to stop being delivered after a few ticks.
        if crate::platform_config::use_physical_timer() {
            unsafe {
                // Write ENABLE=1, IMASK=1 — tells HVF "guest is managing the timer"
                core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) 3u64, options(nomem, nostack));
                core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
            }
        } else {
            unsafe {
                // Write ENABLE=1, IMASK=1 — tells HVF "guest is managing the timer"
                core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 3u64, options(nomem, nostack));
                core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
            }
        }

        // Now arm: writes CVAL (future) + CTL=1 (ENABLE=1, IMASK=0) — unmasks
        arm_timer(ticks_per_interrupt);
        let irq = timer_irq();
        gic::Gicv2::enable_irq(irq as u8);
        crate::serial_println!(
            "[timer] Using {} timer (PPI {})",
            if irq == PHYS_TIMER_IRQ {
                "physical"
            } else {
                "virtual"
            },
            irq
        );
    }

    TIMER_INITIALIZED.store(true, Ordering::Release);
    log::info!("ARM64 timer interrupt initialized");
}

/// Advance the local compare for a sleeping deadline; LAPIC is the x86 counterpart.
pub fn request_wakeup(deadline_ns: u64) -> bool {
    if !TIMER_INITIALIZED.load(Ordering::Acquire) { return false; }
    let frequency = super::timer::frequency_hz();
    if frequency == 0 { return false; }
    crate::arch_without_interrupts(|| {
        let cpu = super::percpu::Aarch64PerCpu::cpu_id() as usize;
        if cpu >= FINE_DEADLINES.len() { return false; }
        // SAFETY: this CPU owns the slot and local IRQs are masked.
        let fine = unsafe { &mut *FINE_DEADLINES[cpu].0.get() };
        if !fine.insert(deadline_ns) { return false; }
        let delta = deadline_ns.saturating_sub(crate::signal::monotonic_nanos()).max(1);
        let ticks = (u128::from(delta) * u128::from(frequency)).div_ceil(1_000_000_000)
            .min(u128::from(u64::MAX)) as u64;
        let (ctl, compare, now): (u64, u64, u64);
        if crate::platform_config::use_physical_timer() {
            unsafe {
                core::arch::asm!("mrs {}, cntp_ctl_el0", out(reg) ctl, options(nomem, nostack));
                core::arch::asm!("mrs {}, cntp_cval_el0", out(reg) compare, options(nomem, nostack));
                core::arch::asm!("mrs {}, cntpct_el0", out(reg) now, options(nomem, nostack));
            }
        } else {
            unsafe {
                core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) ctl, options(nomem, nostack));
                core::arch::asm!("mrs {}, cntv_cval_el0", out(reg) compare, options(nomem, nostack));
                core::arch::asm!("mrs {}, cntvct_el0", out(reg) now, options(nomem, nostack));
            }
        }
        let remaining = compare.wrapping_sub(now) as i64;
        if ctl & 3 != 1 || remaining <= 0 || remaining as u64 > ticks { arm_timer(ticks.max(1)); }
        true
    })
}
fn fine_interval(ticks: u64, delivery: bool) -> u64 {
    // While the profiler samples, an arm is at most its sampling interval.
    #[cfg(feature = "profile")]
    let ticks = crate::profile::clamp_interval(ticks);
    crate::arch_without_interrupts(|| {
        let cpu = super::percpu::Aarch64PerCpu::cpu_id() as usize;
        let Some(fine) = FINE_DEADLINES.get(cpu) else { return ticks; };
        // SAFETY: this CPU owns the slot and the wrapper masks local IRQs.
        let fine = unsafe { &mut *fine.0.get() };
        let now = crate::signal::monotonic_nanos();
        let deadline = fine.next();
        if deadline == u64::MAX { return ticks; }
        if now >= deadline {
            if !delivery { return 1; }
            crate::time::wakeup::record_wake(deadline, now);
            fine.expire(now);
        }
        let deadline = fine.next();
        if deadline == u64::MAX { return ticks; }
        ticks.min(counts_in(deadline.saturating_sub(now)).max(1))
    })
}

/// Counts of the timer in `ns`, rounded up.
fn counts_in(ns: u64) -> u64 {
    const SECOND: u64 = 1_000_000_000;
    let frequency = super::timer::frequency_hz();
    match ns.checked_mul(frequency) {
        Some(product) => product.div_ceil(SECOND),
        // Minutes away or more.
        None => (u128::from(ns) * u128::from(frequency)).div_ceil(SECOND.into())
            .min(u64::MAX.into()) as u64,
    }
}

/// Whether `cpu` has a fine deadline due now: its timer interrupt delivers it,
/// so it is not a profiler sub-tick. IRQ context; under split EOI local IRQs
/// may be open here, so the read masks them as `fine_interval` does.
#[cfg(feature = "profile")]
fn fine_deadline_due(cpu: usize) -> bool {
    let Some(fine) = FINE_DEADLINES.get(cpu) else { return false; };
    let next = crate::arch_without_interrupts(|| {
        // SAFETY: this CPU owns the slot and local IRQs are masked, so no
        // nested `fine_interval` holds it.
        unsafe { &*fine.0.get() }.next()
    });
    next <= crate::signal::monotonic_nanos()
}

/// Arm the timer to fire after `ticks` counter increments from now.
///
/// Uses CVAL (absolute compare value) instead of TVAL, and never disables the
/// timer (ENABLE stays 1 at all times). The re-arm sequence is:
///   1. Read current counter (CNTVCT or CNTPCT)
///   2. Write CVAL = counter + ticks (future deadline)
///   3. Write CTL = 1 (ENABLE=1, IMASK=0) — unmasks the timer
///
/// This matches Linux's `set_next_event` pattern. The caller (timer interrupt
/// handler) sets IMASK=1 at handler entry to acknowledge the interrupt to the
/// hypervisor's vtimer masking logic, then this function clears IMASK when the
/// new deadline is safely in the future (ISTATUS=0).

fn arm_timer(ticks: u64) {
    let ticks = fine_interval(ticks, false);
    if crate::platform_config::use_physical_timer() {
        unsafe {
            // Read current physical counter
            let cnt: u64;
            core::arch::asm!("mrs {}, cntpct_el0", out(reg) cnt, options(nomem, nostack));
            // Write absolute compare value
            let cval = cnt.wrapping_add(ticks);
            core::arch::asm!("msr cntp_cval_el0, {}", in(reg) cval, options(nomem, nostack));
            // Enable and unmask: ENABLE=1, IMASK=0 → CTL=1
            core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        }
    } else {
        unsafe {
            // Read current virtual counter
            let cnt: u64;
            core::arch::asm!("mrs {}, cntvct_el0", out(reg) cnt, options(nomem, nostack));
            // Write absolute compare value (matches Linux's set_next_event)
            let cval = cnt.wrapping_add(ticks);
            core::arch::asm!("msr cntv_cval_el0, {}", in(reg) cval, options(nomem, nostack));
            // Enable and unmask: ENABLE=1, IMASK=0 → CTL=1
            core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        }
    }
    super::irq_mask_account::armed(ticks);
}

/// The idle loop, with interrupts masked, waits next with its tick stopped:
/// interrupt it for what is due `ns` after the counter read `from`, or for an
/// earlier fine deadline, however far away. With neither (`ns` is `u64::MAX`)
/// the timer is off, and another interrupt ends the wait. Returns the counts
/// until what is due, `u64::MAX` for nothing.
///
/// `ahead` turns that time and a tick, in counts, into the time to arm for. The
/// compare is set from `from` and not from the counter now, which a host that
/// stops the CPU on the way here moves on; one that has passed by then
/// interrupts at once.
pub fn arm_idle_wait(from: u64, ns: u64, ahead: impl FnOnce(u64, u64) -> u64) -> u64 {
    let due = fine_interval(if ns == u64::MAX { ns } else { counts_in(ns) }, false);
    if due == u64::MAX {
        turn_virtual_timer_off();
        super::irq_mask_account::disarmed();
    } else {
        let armed = ahead(due, TICKS_PER_INTERRUPT.load(Ordering::Relaxed));
        set_virtual_compare(from.saturating_add(armed));
        super::irq_mask_account::armed(armed);
    }
    due
}

/// Have this CPU's virtual timer interrupt no more until it is armed again: the
/// state it is in before its first arm (`init`).
fn turn_virtual_timer_off() {
    // SAFETY: writes this CPU's own timer register. ENABLE=1, IMASK=1.
    unsafe {
        core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 3u64, options(nomem, nostack));
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
    }
}

/// Have this CPU's virtual timer interrupt at `compare`, or now if it has passed.
fn set_virtual_compare(compare: u64) {
    // SAFETY: writes this CPU's own timer registers. ENABLE=1, IMASK=0.
    unsafe {
        core::arch::asm!("msr cntv_cval_el0, {}", in(reg) compare, options(nomem, nostack));
        core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
    }
}

/// The idle loop's wait ended, with interrupts still masked. Bring the global
/// tick up to the counter and put the next timer interrupt within a tick. One
/// that is already due stays as it is, for the unmask to take. Returns the tick,
/// and for how many counts the interrupt has been due.
pub fn restore_tick() -> (u64, u64) {
    let (ctl, compare, now): (u64, u64, u64);
    // SAFETY: reads this CPU's own timer registers.
    unsafe {
        core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) ctl, options(nomem, nostack));
        core::arch::asm!("mrs {}, cntv_cval_el0", out(reg) compare, options(nomem, nostack));
        core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) now, options(nomem, nostack));
    }
    let ticks = TICKS_PER_INTERRUPT.load(Ordering::Relaxed);
    let off = ctl & 3 != 1;
    if off || compare.saturating_sub(now) > ticks {
        arm_timer(ticks);
    }
    (tick_now(), if off { 0 } else { now.saturating_sub(compare) })
}

#[inline(always)]
fn trace_kernel_resume_timer_irq(frame: &Aarch64ExceptionFrame, kind: u16) {
    let thread_ptr =
        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::current_thread_ptr()
            as *const crate::task::thread::Thread;
    if thread_ptr.is_null() {
        return;
    }

    let thread = unsafe { &*thread_ptr };
    if thread.owner_pid.is_none() || !thread.blocked_in_syscall {
        return;
    }

    let tid = (thread.id() as u32) & 0xFFFF;
    crate::tracing::record_event(
        crate::tracing::TraceEventType::KERNEL_RESUME_IRQ_INFO,
        0,
        ((kind as u32) << 16) | tid,
    );
    crate::tracing::record_event(
        crate::tracing::TraceEventType::KERNEL_RESUME_IRQ_ELR,
        0,
        frame.elr as u32,
    );
    crate::tracing::record_event(
        crate::tracing::TraceEventType::KERNEL_RESUME_IRQ_X29,
        0,
        frame.x29 as u32,
    );
    crate::tracing::record_event(
        crate::tracing::TraceEventType::KERNEL_RESUME_IRQ_X30,
        0,
        frame.x30 as u32,
    );

    if (kind & 0xFF) == crate::arch_impl::aarch64::context_switch::TRACE_KERNEL_RESUME_IRQ_RESCHED_TAIL
    {
        let interrupted_sp = frame as *const _ as u64 + 272;
        let slot_x30 = unsafe { core::ptr::read_volatile((interrupted_sp + 0x48) as *const u64) };
        crate::tracing::record_event(
            crate::tracing::TraceEventType::KERNEL_RESUME_IRQ_SLOTX30,
            0,
            slot_x30 as u32,
        );
    }
}

/// Timer interrupt handler - minimal work in interrupt context
///
/// This is called from handle_irq() when IRQ 27 (virtual timer) fires.
/// Each CPU fires its own timer (PPI 27 is per-CPU). The handler:
/// 1. Re-arms the timer for the next interrupt
/// 2. CPU 0 only: updates global wall clock time
/// 3. CPU 0 only: polls keyboard input
/// 4. All CPUs: decrements per-CPU time quantum
/// 5. CPU 0 only: sets need_resched if quantum expired (Phase 2: only CPU 0 schedules)
#[no_mangle]
pub extern "C" fn timer_interrupt_handler(frame: *const Aarch64ExceptionFrame) {
    // Fatal takeover ends peer scheduling once their device accesses have drained.
    crate::gpu::panic::stop_if_terminal();

    let resume_irq_kind = if frame.is_null() {
        None
    } else {
        crate::arch_impl::aarch64::context_switch::classify_kernel_resume_irq_elr(
            unsafe { &*frame }.elr,
        )
    };

    if let (Some(kind), false) = (resume_irq_kind, frame.is_null()) {
        trace_kernel_resume_timer_irq(unsafe { &*frame }, kind);
    }

    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;

    // The profiler's PC sample. Between two scheduler ticks its interrupts only
    // sample: acknowledge, re-arm and return, so the tick bookkeeping below
    // keeps its 1 ms rhythm. An interrupt with a fine deadline due is a full one.
    #[cfg(feature = "profile")]
    {
        if let Some(frame) = unsafe { frame.as_ref() } {
            crate::profile::sample(frame, cpu_id);
        }
        if crate::profile::subtick(cpu_id, TICKS_PER_INTERRUPT.load(Ordering::Relaxed))
            && !fine_deadline_due(cpu_id)
        {
            unsafe {
                core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 3u64, options(nomem, nostack));
                core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
            }
            arm_timer(TICKS_PER_INTERRUPT.load(Ordering::Relaxed));
            return;
        }
    }

    // Use the entry frame's saved pre-IRQ PSTATE. A nested IRQ can overwrite
    // live SPSR_EL1 before this handler reads it; bits [9:6] are the DAIF mask.
    if cpu_id < 8 {
        let (elr, lr) = if let Some(frame) = unsafe { frame.as_ref() } {
            TIMER_TICK_DAIF[cpu_id].store(frame.spsr, Ordering::Relaxed);
            (frame.elr, frame.x30)
        } else {
            (0, 0)
        };
        let tick = TIMER_TICK_COUNT[cpu_id]
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        // This CPU's installed thread stays live throughout the interrupt.
        let (tid, counts) = unsafe { crate::task::thread::arm_current_thread_ptr().as_ref() }
            .map_or((0, [0; 2]), |thread| {
                (thread.id(), thread.lockup_progress.counts())
            });
        crate::task::lockup::record_running_tick(cpu_id, tick, elr, lr, tid, counts);
    }

    // CPU 0 only: emit raw serial breadcrumb for first 10 ticks.
    // Shows 'T0' through 'T9' so we can see exactly when timer ticks stop
    // relative to fork/context-switch breadcrumbs in the serial log.
    if cpu_id == 0 {
        let count = TIMER_TICK_COUNT[0].load(Ordering::Relaxed);
        if count <= 10 {
            emit_tick_breadcrumb(count);
        }
    }

    // Mask the timer interrupt at the source (set IMASK=1, keep ENABLE=1).
    // This de-asserts the PPI line, which signals the hypervisor (Parallels/HVF)
    // that the guest has acknowledged the interrupt. Without this, the HVF
    // vtimer stays permanently masked because it never sees the guest acknowledge.
    // Linux does the same: arch_timer_handler_virt sets IMASK before calling
    // the clockevents handler.
    //
    // For VMware: write to BOTH virtual and physical timer CTLs (matching the
    // existing dual-write pattern since we don't know which timer fires).
    // For QEMU/Parallels: write to virtual timer only.
    if crate::platform_config::is_vmware() {
        unsafe {
            // CTL = ENABLE(1) | IMASK(1<<1) = 0b11 = 3
            core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 3u64, options(nomem, nostack));
            core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) 3u64, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        }
    } else {
        unsafe {
            // CTL = ENABLE(1) | IMASK(1<<1) = 0b11 = 3
            core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 3u64, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        }
    }

    // arm_timer at the TOP of the handler — unconditional re-arm before any
    // handler work, to prevent IMASK death if the handler hangs.
    //
    // Added in PR #336 after review; original fix in commit e4e16b68
    // (2026-03-29): "move arm_timer to top of handler — prevents IMASK death
    // when handler work hangs".
    //
    // Invariant: after the IMASK=1 write above (which tells HVF the guest is
    // acknowledging the interrupt), the very next thing is an unconditional
    // re-arm that clears IMASK and sets a future CVAL. This MUST happen
    // BEFORE any potentially-blocking handler work (keyboard poll, USB XHCI
    // poll, scheduler bookkeeping). If the handler later hangs on a lock,
    // the timer is already re-armed with IMASK=0 so the CPU's vtimer keeps
    // ticking instead of dying permanently.
    //
    // So keep the re-arm here: don't move it later in the handler ("just a
    // quick poll first, then arm" has been tried and regresses to
    // IMASK-death), don't gate it on any condition (every timer-handler entry
    // re-arms, unconditionally, even if the previous arm happened 1µs ago),
    // and don't replace the direct CNTV_CTL=1 + CVAL write with an arm
    // function that could take a lock.
    //
    // Diagnostic proof of the IMASK-death class is in the e4e16b68 commit
    // message: `timer_ctl[0]=0x7 (ENABLE=1, IMASK=1, ISTATUS=1)` on a dead
    // CPU0 before the fix. See also planning/cpu0-user-guard-autopsy
    // for the broader CPU0-liveness story.
    let ticks = fine_interval(TICKS_PER_INTERRUPT.load(Ordering::Relaxed), true);
    if crate::platform_config::is_vmware() {
        // VMware: re-arm both timers using CVAL (absolute compare value)
        unsafe {
            let vcnt: u64;
            core::arch::asm!("mrs {}, cntvct_el0", out(reg) vcnt, options(nomem, nostack));
            let vcval = vcnt.wrapping_add(ticks);
            core::arch::asm!("msr cntv_cval_el0, {}", in(reg) vcval, options(nomem, nostack));
            core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
            let pcnt: u64;
            core::arch::asm!("mrs {}, cntpct_el0", out(reg) pcnt, options(nomem, nostack));
            let pcval = pcnt.wrapping_add(ticks);
            core::arch::asm!("msr cntp_cval_el0, {}", in(reg) pcval, options(nomem, nostack));
            core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        }
        super::irq_mask_account::armed(ticks);
    } else {
        arm_timer(ticks);
    }
    // ═══════════════════════════════════════════════════════════════════════

    // Snapshot CNTV_CTL_EL0 for this CPU — captures the timer hardware state
    // after re-arm. Should show CTL=1 (ENABLE=1, IMASK=0) or CTL=5 if ISTATUS.
    let cntv_ctl: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) cntv_ctl, options(nomem, nostack));
    }
    if cpu_id < 8 {
        TIMER_TICK_CNTV_CTL[cpu_id].store(cntv_ctl, Ordering::Relaxed);
    }

    // CPU 0 only: snapshot the absolute timer deadline (CVAL) and the current
    // counter (CNTVCT) right after arm_timer set the new CVAL.  At timeout
    // diagnosis time we compare these with the then-current CNTVCT to determine
    // whether CVAL is sane (cntvct_at_arm + 24000) and whether the timer has
    // long since expired (delta >> 0) or is impossibly in the future.
    if cpu_id == 0 {
        let cval: u64;
        let cntvct: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntv_cval_el0", out(reg) cval, options(nomem, nostack));
            core::arch::asm!("mrs {}, cntvct_el0", out(reg) cntvct, options(nomem, nostack));
        }
        CPU0_LAST_CVAL.store(cval, Ordering::Relaxed);
        CPU0_LAST_CNTVCT.store(cntvct, Ordering::Relaxed);
    }

    // Track hardware CPU identity vs software cpu_id for mismatch detection.
    let hw_cpu: u64;
    unsafe {
        core::arch::asm!("mrs {}, mpidr_el1", out(reg) hw_cpu, options(nomem, nostack));
    }
    let hw_cpu_id = (hw_cpu & 0xFF) as usize;
    if cpu_id < 8 {
        TIMER_TICK_HW_CPU[cpu_id].store(hw_cpu_id as u64, Ordering::Relaxed);
    }
    if hw_cpu_id < 8 {
        TIMER_TICK_HW_COUNT[hw_cpu_id].fetch_add(1, Ordering::Relaxed);
    }

    // CPU 0 only: capture the interrupted PC (ELR_EL1).
    // ELR_EL1 holds the address CPU 0 was executing when this timer interrupt
    // fired. After CPU 0 stops receiving interrupts, this is the last known PC.
    if cpu_id == 0 {
        let elr: u64;
        unsafe {
            core::arch::asm!("mrs {}, elr_el1", out(reg) elr, options(nomem, nostack));
        }
        CPU0_LAST_TIMER_ELR.store(elr, Ordering::Relaxed);
    }

    // Every CPU: bring the global tick up to the counter. Counting interrupts
    // instead lost the time each one was late by, and an idle CPU's are often
    // late under emulation: CPU 0 idle while a process computed on CPU 2 saw
    // 1,006 ticks in 3,347 ms, so CPU time charged from the tick ran at 30% of
    // the clock and RLIMIT_CPU fired more than three times late. Before the
    // counter is calibrated, CPU 0 counts interrupts as it always has.
    let tick = match super::timer::milliseconds_since_base() {
        Some(ms) => crate::time::timer::advance_ticks_to(ms),
        None => {
            if cpu_id == 0 {
                crate::time::timer_interrupt();
            }
            crate::time::get_ticks()
        }
    };

    // Trace timer tick (lock-free counter + optional event recording)
    trace_timer_tick(tick);

    // The ticks this CPU has been awake for since its previous timer interrupt,
    // which its thread's quantum is charged. Idle time is timed from the
    // scheduler's idle transitions (`note_cpu_idle_change`); this only credits an
    // idle stretch still open.
    let elapsed_ticks = if cpu_id < crate::arch_impl::aarch64::constants::MAX_CPUS {
        let last = CPU_LAST_TICK[cpu_id].swap(tick, Ordering::Relaxed);
        if last == NO_TICK_YET {
            CPU_FIRST_TICK[cpu_id].store(tick, Ordering::Relaxed);
        }
        if scheduler::is_cpu_idle(cpu_id) {
            credit_idle(cpu_id, tick, true);
        }
        match last {
            NO_TICK_YET => 1,
            last => tick.saturating_sub(last.max(scheduler::tickless::live_tick(cpu_id))),
        }
    } else {
        1
    };

    // Increment timer interrupt counter (used for debugging when needed)
    let _count = TIMER_INTERRUPT_COUNT.fetch_add(1, Ordering::Relaxed) + 1;

    look(tick);

    // Cross-CPU timer rescue: if CPU 0's timer appears dead (tick count frozen
    // while other CPUs are advancing), send an SGI_TIMER_REARM IPI to CPU 0.
    // This forces CPU 0 to re-arm its vtimer from inside an interrupt handler
    // context, which the Parallels/HVF VMM will observe on the SGI's VM exit.
    // Only CPU 1 does this check (every 100 ticks) to avoid IPI storms.
    if cpu_id == 1 && _count % 100 == 0 {
        let cpu0_ticks = TIMER_TICK_COUNT[0].load(Ordering::Relaxed);
        let my_ticks = TIMER_TICK_COUNT[1].load(Ordering::Relaxed);
        // If CPU 0 has ≤10 ticks and we have >100, CPU 0's timer is dead
        if cpu0_ticks <= 10 && my_ticks > 100 {
            crate::arch_impl::aarch64::gic::send_sgi(
                crate::arch_impl::aarch64::constants::SGI_TIMER_REARM as u8,
                0, // target CPU 0
            );
        }
    }

    // Decrement per-CPU quantum and check for reschedule
    let quantum_idx = if cpu_id < crate::arch_impl::aarch64::constants::MAX_CPUS {
        cpu_id
    } else {
        0
    };
    // Coalesced/masked IRQs are not elapsed time: charge the counter-derived
    // ticks already credited above, rather than stretching a quantum until
    // ten IRQs have finally been delivered.
    let remaining = CURRENT_QUANTUM[quantum_idx].load(Ordering::Relaxed)
        .saturating_sub(elapsed_ticks.min(u32::MAX as u64) as u32);
    if remaining == 0 {
        // Quantum expired - request reschedule (all CPUs participate)
        scheduler::set_need_resched();
        CURRENT_QUANTUM[quantum_idx].store(TIME_QUANTUM, Ordering::Relaxed);
    } else {
        CURRENT_QUANTUM[quantum_idx].store(remaining, Ordering::Relaxed);
    }

    // IDLE CPU FAST PATH: If this CPU is running its idle thread, always
    // request reschedule on every timer tick. This ensures that threads
    // added to the ready queue (by unblock() on another CPU) are picked up
    // within one timer tick (~5ms) instead of waiting for a full quantum
    // (~50ms). The scheduling decision quickly returns None if the ready
    // queue is empty, so the overhead is negligible for idle CPUs.
    // A busy CPU discovers expired timers on the next available IRQ too;
    // expiry and recipient selection remain outside this handler.
    if scheduler::is_cpu_idle(cpu_id) || scheduler::timer_deadline_due() {
        scheduler::set_need_resched();
    }
    // This CPU's tick is on; those of idle CPUs may be off.
    scheduler::tickless::wake_for_work(cpu_id);

    if let (Some(kind), false) = (resume_irq_kind, frame.is_null()) {
        trace_kernel_resume_timer_irq(unsafe { &*frame }, kind | 0x100);
    }
}

/// Dump GIC register state for VMware timer debugging.
/// Probes multiple known GIC addresses to discover working hardware.
fn dump_gic_state() {
    let gic_ver = crate::platform_config::gic_version();
    let gicd_base = crate::platform_config::gicd_base_phys();
    let gicc_base = crate::platform_config::gicc_base_phys();
    let gicr_base = crate::platform_config::gicr_base_phys();
    crate::serial_println!(
        "[timer] GIC version={} GICD={:#x} GICC={:#x} GICR={:#x}",
        gic_ver,
        gicd_base,
        gicc_base,
        gicr_base
    );

    const HHDM: u64 = 0xFFFF_0000_0000_0000;

    // Probe multiple known GIC addresses to find which one responds
    // 0xFFFFFFFF means non-functional (unmapped or no hardware)
    let probe_addrs: &[(u64, &str)] = &[
        (gicd_base, "reported GICD"),
        (gicc_base, "reported GICC"),
        (gicr_base, "reported GICR"),
        (0x0800_0000, "QEMU GICv2 GICD"),
        (0x0801_0000, "QEMU GICv2 GICC"),
        (0x0201_0000, "Parallels GICD"),
        (0x0250_0000, "Parallels GICR"),
        (0x3FFF_0000, "near UART region"),
    ];

    for &(addr, label) in probe_addrs {
        if addr == 0 {
            continue;
        }
        // Use the fault-tolerant probe so a non-responding address (DFSC=0x10)
        // doesn't crash the kernel.  This is especially important on M5 Max
        // where the loader may report a GICR base that causes an External Abort.
        let ctlr = crate::arch_impl::aarch64::gic::probe_mmio_u32(addr as usize);
        let pidr2 = crate::arch_impl::aarch64::gic::probe_mmio_u32(addr as usize + 0xFE8);
        match (ctlr, pidr2) {
            (None, _) | (_, None) => {
                crate::serial_println!(
                    "[gic-probe] {:#010x} ({}) FAULT (External Abort)",
                    addr,
                    label
                );
            }
            (Some(c), Some(p)) => {
                let ok = c != 0xFFFF_FFFF;
                crate::serial_println!(
                    "[gic-probe] {:#010x} ({}) CTLR={:#010x} PIDR2={:#010x} {}",
                    addr,
                    label,
                    c,
                    p,
                    if ok { "<<< FOUND" } else { "" }
                );
            }
        }
    }

    if let Some(interface) = super::gic::system_register_cpu_interface() {
        let pmr = interface.priority_mask();
        let grpen = interface.group1_enable();
        let bpr = interface.group1_binary_point();
        let sre = interface.system_register_enable();
        crate::serial_println!(
            "[timer] ICC regs: PMR={:#x} GRPEN1={:#x} BPR1={:#x} SRE={:#x}",
            pmr,
            grpen,
            bpr,
            sre
        );
    }

    // Read GICD registers
    unsafe {
        let gicd = (HHDM + gicd_base) as *const u32;
        let gicd_ctlr = core::ptr::read_volatile(gicd.add(0));
        let gicd_isenabler0 = core::ptr::read_volatile(gicd.byte_add(0x100));
        crate::serial_println!(
            "[timer] GICD@{:#x}: CTLR={:#x} ISENABLER0={:#x}",
            gicd_base,
            gicd_ctlr,
            gicd_isenabler0
        );
    }

    // Read GICR registers (redistributor manages PPIs on GICv3).
    // Only read if the GICR base has been validated by the GIC probe mechanism.
    // On M5 Max under Parallels the loader may report a wrong GICR base and
    // reading it causes a Synchronous External Abort (DFSC=0x10).
    if gicr_base != 0
        && crate::arch_impl::aarch64::gic::GICR_VALID.load(core::sync::atomic::Ordering::Acquire)
    {
        unsafe {
            // GICR has RD_base (64KB) + SGI_base (64KB) per CPU
            // SGI_base is at offset 0x10000 from RD_base
            let gicr_rd = (HHDM + gicr_base) as *const u32;
            let gicr_waker = core::ptr::read_volatile(gicr_rd.byte_add(0x014));
            let gicr_sgi = (HHDM + gicr_base + 0x10000) as *const u32;
            let gicr_isenabler0 = core::ptr::read_volatile(gicr_sgi.byte_add(0x100));
            let gicr_ispendr0 = core::ptr::read_volatile(gicr_sgi.byte_add(0x200));
            let gicr_igroupr0 = core::ptr::read_volatile(gicr_sgi.byte_add(0x080));
            let ppi27_en = (gicr_isenabler0 >> 27) & 1;
            let ppi30_en = (gicr_isenabler0 >> 30) & 1;
            let ppi27_pend = (gicr_ispendr0 >> 27) & 1;
            let ppi30_pend = (gicr_ispendr0 >> 30) & 1;
            crate::serial_println!(
                "[timer] GICR@{:#x}: WAKER={:#x} ISENABLER0={:#010x} ISPENDR0={:#010x} IGROUPR0={:#010x}",
                gicr_base, gicr_waker, gicr_isenabler0, gicr_ispendr0, gicr_igroupr0);
            crate::serial_println!(
                "[timer] GICR PPI27: en={} pend={} | PPI30: en={} pend={}",
                ppi27_en,
                ppi27_pend,
                ppi30_en,
                ppi30_pend
            );

            // Read priority for PPIs 27 and 30
            // GICR_IPRIORITYR covers 4 IRQs per 32-bit register
            let prio_reg6 = core::ptr::read_volatile(gicr_sgi.byte_add(0x400 + 6 * 4)); // IRQs 24-27
            let prio_reg7 = core::ptr::read_volatile(gicr_sgi.byte_add(0x400 + 7 * 4)); // IRQs 28-31
            let prio27 = (prio_reg6 >> 24) & 0xFF;
            let prio30 = (prio_reg7 >> 16) & 0xFF;
            crate::serial_println!(
                "[timer] PPI27 priority={:#x} PPI30 priority={:#x}",
                prio27,
                prio30
            );
        }
    } else if gicr_base != 0 {
        crate::serial_println!(
            "[timer] GICR@{:#x}: skipped (not validated — probe failed or not yet run)",
            gicr_base
        );
    }
}

/// This CPU's look for a lockup and at CPU 0, from its timer interrupt at
/// `tick`, unless a CPU has looked in this tick or is looking now.
fn look(tick: u64) {
    if WATCHDOG_LOOKED_AT.load(Ordering::Relaxed) >= tick
        || WATCHDOG_LOOKING.swap(true, Ordering::Acquire)
    {
        return;
    }
    if WATCHDOG_LOOKED_AT.load(Ordering::Relaxed) < tick {
        WATCHDOG_LOOKED_AT.store(tick, Ordering::Relaxed);
        let looks = WATCHDOG_LOOKS.load(Ordering::Relaxed) + 1;
        WATCHDOG_LOOKS.store(looks, Ordering::Relaxed);
        check_soft_lockup(looks);
        check_cpu0(looks, tick);
        // Heartbeat as a trace event (lock-free, ~5 instructions). All xHCI
        // diagnostic atomics remain for GDB inspection; no serial output.
        if looks % 2000 == 0 {
            crate::tracing::providers::irq::trace_heartbeat_marker(
                (tick / TARGET_TIMER_HZ) as u32,
            );
        }
    }
    WATCHDOG_LOOKING.store(false, Ordering::Release);
}

/// The CPU 0 regression alarm.
///
/// Installed by PR #334 (2026-04-22) after the CPU0 user-guard dispatch loop
/// cost ~1 week to diagnose: CPU 0 took no timer interrupts and ran nothing
/// while the other CPUs worked, which the lockup check does not see, as their
/// context switches and syscalls are progress. This would have caught it on its
/// first boot instead of letting users hunt "cursor doesn't work" symptoms for
/// days.
///
/// CPU 0 is live when it has just taken a timer interrupt or woken, and for as
/// long as it waits in its idle loop with its tick stopped, by its own record
/// (`tickless::live_tick`). One that is overdue there, by its deadline or by an
/// interrupt it was sent, is not. The alarm fires a `panic!` when it was live in
/// fewer than a tenth of a window's looks.
///
/// A panic is intentionally loud: this regression SHOULD make the system
/// unbootable because silent degradation was the whole problem.
///
/// Background: planning/cpu0-user-guard-autopsy/README.md.
fn check_cpu0(looks: u64, tick: u64) {
    let ticked = match CPU_LAST_TICK[0].load(Ordering::Relaxed) {
        NO_TICK_YET => 0,
        last => last,
    };
    let quiet = tick.saturating_sub(ticked.max(scheduler::tickless::live_tick(0)));
    let live = CPU0_LIVE_LOOKS.load(Ordering::Relaxed) + u64::from(quiet <= CPU0_QUIET_TICKS);
    if looks % CPU0_WINDOW_LOOKS != 0 {
        CPU0_LIVE_LOOKS.store(live, Ordering::Relaxed);
        return;
    }
    CPU0_LIVE_LOOKS.store(0, Ordering::Relaxed);
    if live * 10 < CPU0_WINDOW_LOOKS && !crate::gpu::panic::terminal() {
        report_cpu0_regression(live, quiet);
    }
}

/// Check for soft lockup, at the watchdog's `looks`th look.
///
/// Compares the current liveness counters against their last observed values.
/// If no context switches, syscalls, or boot-test coordinator heartbeats occur for
/// LOCKUP_THRESHOLD_TICKS looks (~5 seconds in which a CPU had its tick), it reports
/// the stall once through `dump_lockup_state`, which frames one bounded
/// `BXCAP` capture. Its `THR` section reads scheduler-published atomics for
/// the lock owner, current threads, and blocked waits.
fn check_soft_lockup(looks: u64) {
    // A fatal GPU takeover parks its users with IRQs masked. Remaining timer
    // ticks do not turn that intentional terminal stop into a scheduler lockup.
    if crate::gpu::panic::terminal() {
        return;
    }
    let ctx_count = crate::task::scheduler::context_switch_count();
    let last_ctx = WATCHDOG_LAST_CTX_SWITCH.load(Ordering::Relaxed);

    // Check context switch progress
    let ctx_progressed = ctx_count != last_ctx;
    if ctx_progressed {
        WATCHDOG_LAST_CTX_SWITCH.store(ctx_count, Ordering::Relaxed);
    }

    // Check syscall progress (system is alive if syscalls are being made)
    let syscall_count = crate::tracing::providers::counters::SYSCALL_TOTAL.aggregate();
    let last_syscall = WATCHDOG_LAST_SYSCALL.load(Ordering::Relaxed);
    let syscall_progressed = syscall_count != last_syscall;
    if syscall_progressed {
        WATCHDOG_LAST_SYSCALL.store(syscall_count, Ordering::Relaxed);
    }

    // Boot tests can run a CPU-0 coordinator outside the scheduler while all
    // userspace is stopped. One relaxed atomic load here lets that coordinator's
    // bounded exit-kick watchdog report the target CPU, instead of this generic
    // watchdog firing first. Production builds do not contain this path.
    #[cfg(feature = "boot_tests")]
    let exit_kick_gate_heartbeat_progressed = {
        let heartbeat = EXIT_KICK_GATE_WATCHDOG_HEARTBEAT.load(Ordering::Relaxed);
        let last_heartbeat = WATCHDOG_LAST_EXIT_KICK_GATE_HEARTBEAT.load(Ordering::Relaxed);
        let progressed = heartbeat != last_heartbeat;
        if progressed {
            WATCHDOG_LAST_EXIT_KICK_GATE_HEARTBEAT.store(heartbeat, Ordering::Relaxed);
        }
        progressed
    };
    #[cfg(not(feature = "boot_tests"))]
    let exit_kick_gate_heartbeat_progressed = false;

    if ctx_progressed || syscall_progressed || exit_kick_gate_heartbeat_progressed {
        // System is making progress — update baseline
        WATCHDOG_LAST_PROGRESS_TICK.store(looks, Ordering::Relaxed);
        WATCHDOG_REPORTED.store(false, Ordering::Relaxed);
        return;
    }

    // No progress on either metric — check how long
    let stall_start = WATCHDOG_LAST_PROGRESS_TICK.load(Ordering::Relaxed);
    if stall_start == 0 {
        // Not yet initialized
        WATCHDOG_LAST_PROGRESS_TICK.store(looks, Ordering::Relaxed);
        return;
    }

    let stall_ticks = looks.wrapping_sub(stall_start);
    if stall_ticks >= LOCKUP_THRESHOLD_TICKS && !WATCHDOG_REPORTED.load(Ordering::Relaxed) {
        // Report the stall even when ready_queue is empty: userspace
        // threads might be stuck in BlockedOnTimer/Blocked state without being
        // woken. The latch below makes this once per uninterrupted episode; it
        // is cleared again above the moment one of the liveness signals moves.
        WATCHDOG_REPORTED.store(true, Ordering::Relaxed);
        dump_lockup_state(stall_ticks);
    }
}

// The timer is not yet acknowledged or rearmed here, so the breadcrumb is
// skipped rather than wait while another CPU owns the UART.
#[cold]
#[inline(never)]
fn emit_tick_breadcrumb(count: u64) {
    crate::serial_line::try_write(&[b'T', b'0' + (count % 10) as u8]);
}

#[cold]
#[inline(never)]
fn report_cpu0_regression(live: u64, quiet: u64) -> ! {
    let mut line = crate::serial_line::Line::new();
    line.bytes(b"\n!!! CPU0 REGRESSION ALARM !!!\n");
    line.bytes(b"CPU0 live in ");
    line.dec(live);
    line.bytes(b" of ");
    line.dec(CPU0_WINDOW_LOOKS);
    line.bytes(b" ticks, quiet for ");
    line.dec(quiet);
    line.bytes(b"\nSee planning/cpu0-user-guard-autopsy/README.md\n");
    panic!(
        "CPU0 timer regression: live in {} of {} ticks, quiet for {}; \
         read planning/cpu0-user-guard-autopsy/README.md \
         before touching anything",
        live, CPU0_WINDOW_LOOKS, quiet
    );
}

/// Dump diagnostic state when a soft lockup is detected.
///
/// The report is five raw string writes -- an opening banner, the stalled
/// duration in seconds and in ticks, and a closing banner -- around one
/// `crate::capture::emit` call. Everything the old report gathered by hand
/// (scheduler rows, process rows, the whole-machine trace dump, a hand-rolled
/// counter list) now comes from the bounded `BXCAP` emitter instead, so this
/// function reaches no allocating snapshot API from the timer IRQ.
///
/// `EDGE.a0` is the stalled count of ticks in which a CPU looked; `EDGE.a1` is
/// `TARGET_TIMER_HZ`, the ticks-per-second that a0 is denominated in. A reader
/// divides one by the other rather than assuming this kernel's tick rate.
///
/// The scheduler evidence comes from fixed slots and shares the BXCAP byte
/// budget with the trace events, counters, and ring metadata.
///
/// `#[cold]` and `#[inline(never)]` for the same reason `capture::emit` carries
/// them: this is a failure-edge dump, and its frame and its constants do not
/// belong in the tick path that merely references it.
/// claim-lint:ok: the flagged word is inside the attribute name
/// `#[inline(never)]`, not a claim; the same annotation and the same reasoning are
/// on `capture::emit` in kernel/src/capture/mod.rs
#[cold]
#[inline(never)]
fn dump_lockup_state(stall_ticks: u64) {
    emit_lockup_progress(stall_ticks);
    crate::capture::emit_lockup(stall_ticks, TARGET_TIMER_HZ);
    crate::serial_line::UnattributedLine::new().bytes(b"!!! END SOFT LOCKUP DUMP !!!\n\n");
}

#[cold]
#[inline(never)]
fn emit_lockup_progress(stall_ticks: u64) {
    let mut line = crate::serial_line::UnattributedLine::new();
    line.bytes(b"\n\n!!! SOFT LOCKUP DETECTED !!!\n");
    line.bytes(b"No watchdog progress for ~");
    line.dec(stall_ticks / TARGET_TIMER_HZ);
    line.bytes(b" seconds (");
    line.dec(stall_ticks);
    line.bytes(b" ticks)\n");
}

/// The detector's clock.
#[cfg(feature = "capture_lockup_oracle")]
pub fn lockup_clock() -> u64 {
    WATCHDOG_LOOKS.load(Ordering::Relaxed)
}

/// The detector's real threshold, readable by the `capture_lockup_oracle`
/// coordinator so that its hold is derived from the constant this file
/// enforces rather than from a second copy of the number.
///
/// Feature-gated on purpose: an ordinary build's visibility is unchanged.
#[cfg(feature = "capture_lockup_oracle")]
pub fn lockup_threshold_ticks() -> u64 {
    LOCKUP_THRESHOLD_TICKS
}

/// Reset the quantum counter for the current CPU (called when switching
/// threads, once the per-CPU current-thread pointer names the thread
/// dispatched): that thread's quantum (`Thread::quantum_ticks`), or
/// `TIME_QUANTUM` when the pointer is null.
pub fn reset_quantum() {
    #[cfg(feature = "boot_tests")]
    RESET_QUANTUM_CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    let idx = if cpu_id < crate::arch_impl::aarch64::constants::MAX_CPUS {
        cpu_id
    } else {
        0
    };
    let thread = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::current_thread_ptr()
        as *const crate::task::thread::Thread;
    // SAFETY: a non-null current-thread pointer names the thread this CPU
    // runs, which stays allocated while it is current.
    let quantum = unsafe { thread.as_ref() }.map_or(TIME_QUANTUM, |thread| thread.quantum_ticks());
    CURRENT_QUANTUM[idx].store(quantum, Ordering::Relaxed);
}

/// Set the current CPU's quantum counter to `ticks`: what is left of the
/// turn of the thread the scheduler keeps on it (`scheduler::rearm_quantum`).
pub fn set_quantum(ticks: u32) {
    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    let idx = if cpu_id < crate::arch_impl::aarch64::constants::MAX_CPUS {
        cpu_id
    } else {
        0
    };
    CURRENT_QUANTUM[idx].store(ticks, Ordering::Relaxed);
}

/// Whether a timer programmed as `ctl`/`cval` already holds this CPU's next
/// tick: enabled, unmasked, and due within one interval of `now` either way.
///
/// A deadline that has passed is a tick the CPU has not taken yet (its
/// interrupt is pending while interrupts are masked). Re-programming it to
/// `now + ticks` withdraws that tick, and moving a future one later keeps it
/// from arriving while the CPU schedules more often than once an interval
/// (#2137).
#[inline(always)]
fn tick_pending(ctl: u64, cval: u64, now: u64, ticks: u64) -> bool {
    let ahead = cval.wrapping_sub(now) as i64;
    ctl & 3 == 1 && ahead <= ticks as i64 && ahead >= -(ticks as i64)
}

/// Re-arm the current CPU's timer using the configured scheduling interval,
/// unless it already holds the next tick.
///
/// Context switches can return to kernel code that briefly masks IRQs before
/// finishing its critical section. Re-programming the per-CPU timer before the
/// resumed thread runs ensures the next tick is pending on this CPU even if the
/// thread immediately re-enters a short interrupt-masked region. A timer that
/// is masked, disabled, or overdue by more than an interval is re-programmed.
pub fn rearm_timer() {
    let ticks = fine_interval(TICKS_PER_INTERRUPT.load(Ordering::Relaxed), false);
    let (vctl, vcval, vnow): (u64, u64, u64);
    unsafe {
        core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) vctl, options(nomem, nostack));
        core::arch::asm!("mrs {}, cntv_cval_el0", out(reg) vcval, options(nomem, nostack));
        core::arch::asm!("mrs {}, cntvct_el0", out(reg) vnow, options(nomem, nostack));
    }

    if crate::platform_config::is_vmware() {
        let (pctl, pcval, pnow): (u64, u64, u64);
        unsafe {
            core::arch::asm!("mrs {}, cntp_ctl_el0", out(reg) pctl, options(nomem, nostack));
            core::arch::asm!("mrs {}, cntp_cval_el0", out(reg) pcval, options(nomem, nostack));
            core::arch::asm!("mrs {}, cntpct_el0", out(reg) pnow, options(nomem, nostack));
        }
        if tick_pending(vctl, vcval, vnow, ticks) && tick_pending(pctl, pcval, pnow, ticks) {
            return;
        }
        // VMware: re-arm both timers using CVAL (absolute compare value).
        // No IMASK dance needed here — rearm_timer is called from context switch
        // paths, not from interrupt handlers, so there's no pending interrupt to ack.
        unsafe {
            // Virtual timer
            let vcnt: u64;
            core::arch::asm!("mrs {}, cntvct_el0", out(reg) vcnt, options(nomem, nostack));
            let vcval = vcnt.wrapping_add(ticks);
            core::arch::asm!("msr cntv_cval_el0, {}", in(reg) vcval, options(nomem, nostack));
            core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
            // Physical timer
            let pcnt: u64;
            core::arch::asm!("mrs {}, cntpct_el0", out(reg) pcnt, options(nomem, nostack));
            let pcval = pcnt.wrapping_add(ticks);
            core::arch::asm!("msr cntp_cval_el0, {}", in(reg) pcval, options(nomem, nostack));
            core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        }
        super::irq_mask_account::armed(ticks);
    } else if !tick_pending(vctl, vcval, vnow, ticks) {
        arm_timer(ticks);
    }
}

/// Get reset_quantum() call count for tests.
#[cfg(feature = "boot_tests")]
pub fn reset_quantum_call_count() -> u64 {
    RESET_QUANTUM_CALL_COUNT.load(Ordering::SeqCst)
}

/// Reset reset_quantum() call count for tests.
#[cfg(feature = "boot_tests")]
pub fn reset_quantum_call_count_reset() {
    RESET_QUANTUM_CALL_COUNT.store(0, Ordering::SeqCst);
}

/// Initialize the timer on a secondary CPU.
///
/// Each CPU has its own virtual timer (PPI 27 is per-CPU). The distributor
/// does not need re-configuration for PPIs. We just arm the timer and enable
/// the interrupt in this CPU's GIC interface.
pub fn init_secondary() {
    super::timer::grant_el0_virtual_counter();
    // CRITICAL: Set IMASK=1 before the first arm to establish HVF vtimer protocol.
    // Same rationale as init() — HVF needs to see the IMASK transition to properly
    // track vtimer state for this secondary CPU.
    if crate::platform_config::use_physical_timer() {
        unsafe {
            core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) 3u64, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        }
    } else {
        unsafe {
            core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 3u64, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        }
    }

    // Arm the timer with the same interval as CPU 0
    let ticks = TICKS_PER_INTERRUPT.load(Ordering::Relaxed);
    arm_timer(ticks);

    // Enable the timer PPI in the GIC for this CPU.
    // PPIs are per-CPU, but ISENABLER0 (IRQs 0-31) is banked per-CPU,
    // so writing to it from this CPU enables it for this CPU.
    use crate::arch_impl::traits::InterruptController;
    crate::arch_impl::aarch64::gic::Gicv2::enable_irq(timer_irq() as u8);
}

/// Check if the timer is initialized
pub fn is_initialized() -> bool {
    TIMER_INITIALIZED.load(Ordering::Acquire)
}

/// Get the current CPU's quantum value (for debugging)
#[allow(dead_code)]
pub fn current_quantum() -> u32 {
    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    let idx = if cpu_id < crate::arch_impl::aarch64::constants::MAX_CPUS {
        cpu_id
    } else {
        0
    };
    CURRENT_QUANTUM[idx].load(Ordering::Relaxed)
}
