//! AHCI (Advanced Host Controller Interface) Storage Driver
//!
//! Implements the AHCI specification for SATA storage access.
//! Used for PCI SATA storage on x86-64 and ARM64, including Parallels.
//!
//! # Architecture
//!
//! AHCI exposes a Host Bus Adapter (HBA) via PCI BAR5 (ABAR).
//! The HBA manages up to 32 ports, each connected to a SATA device.
//! Communication uses DMA with command lists and FIS (Frame Information
//! Structures) in host memory.
//!
//! # Memory Layout (per port)
//!
//! - Command List: 1 KB (32 × 32-byte command headers)
//! - Received FIS: 256 bytes
//! - Command Tables: 256 bytes each (CFIS + PRDT)

#![allow(dead_code)]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
// The driver's locks raise the preemption depth while held (DEV-61): a
// holder cannot be switched out while a thread braked on its CPU spins on
// the lock, as the watchdog feeder was on the R240 with boot_storage
// spinning behind it.
use crate::sync::{SpinLock, SpinLockGuard};

/// A port's slot-0 ownership section, from `begin_port_io` to `end_port_io`.
type PortIoGuard = SpinLockGuard<'static, ()>;

use crate::task::completion::{Completion, WaitStage};

mod admission;
use admission::Admission;
use super::block_wait::AdmissionWait;
use crate::task::park::IoContext;
mod command_ring;
use command_ring::{CommandRing, Event, EventKind};
mod geometry;
mod identify;
#[cfg(target_arch = "x86_64")]
mod timeout_msi;
#[cfg(target_arch = "x86_64")]
mod port_dma;
#[cfg(target_arch = "x86_64")]
pub(crate) use timeout_msi::record_lapic_sample;

static COMMAND_HISTORY: [CommandRing; MAX_PORTS] = [const { CommandRing::new() }; MAX_PORTS];
static LOST_NOTIFICATIONS: [crate::log_notice::Record; MAX_PORTS] =
    [const { crate::log_notice::Record::new() }; MAX_PORTS];

/// Observational samples only. Register fields at wait boundaries are
/// unsampled (0); those boundaries use atomics without MMIO under the scheduler.
#[inline]
fn trace_command_event(
    port: usize, token: u32, slot: u8, kind: EventKind,
    ci: u32, port_is: u32, tfd: u32, hba_is: u32,
) {
    COMMAND_HISTORY[port].record(Event {
        kind, slot, token, ci, port_is, tfd, hba_is,
        active: PORT_ACTIVE_MASK[port].load(Ordering::Relaxed),
        done: AHCI_COMPLETIONS[port][0].done.load(Ordering::Relaxed),
        waiter: AHCI_COMPLETIONS[port][0].waiter_tid(),
    });
}

#[inline]
fn trace_wait_event(port: usize, token: u32, stage: WaitStage) {
    let kind = match stage {
        WaitStage::Park => EventKind::WaitPark,
        WaitStage::Wake => EventKind::WaitWake,
        WaitStage::Recheck => EventKind::WaitRecheck,
    };
    trace_command_event(port, token, 0, kind, 0, 0, 0, 0);
}

#[inline]
fn trace_retirement(port: usize, token: u32, slot: u8, active: u32, ci: u32, port_is: u32, drain: bool) {
    let kind = if active & !ci == 0 {
        EventKind::RetireSingle
    } else if drain {
        EventKind::RetireDrain
    } else {
        EventKind::RetireNormal
    };
    trace_command_event(port, token, slot, kind, ci, port_is, 0, 0);
}

/// Serial formatting is confined to the existing timeout path.
struct CommandHistorySerial;
impl core::fmt::Write for CommandHistorySerial {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        crate::serial_print!("{}", text);
        Ok(())
    }

    fn write_fmt(&mut self, args: core::fmt::Arguments<'_>) -> core::fmt::Result {
        crate::serial_print!("{}", args);
        Ok(())
    }
}

use crate::block::stats::{self, Kind, Request, Stats};
use crate::block::{read_failure::AhciReadError, BlockDevice, BlockError};
use crate::drivers::pci;

/// Some ARM64 LL/SC paths are sensitive to stronger-than-natural alignment for
/// 32-bit atomics in IRQ context. Keep these per-port ISR atomics on 8-byte
/// boundaries so each lane is naturally isolated.
#[repr(align(8))]
struct AlignedAtomicU32(AtomicU32);

impl AlignedAtomicU32 {
    const fn new(value: u32) -> Self {
        Self(AtomicU32::new(value))
    }
}

impl core::ops::Deref for AlignedAtomicU32 {
    type Target = AtomicU32;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// HHDM base for memory-mapped access.
#[cfg(target_arch = "aarch64")]
const HHDM_BASE: u64 = 0xFFFF_0000_0000_0000;

/// Clean (flush) a range of memory from CPU caches to the point of coherency.
///
/// Must be called after writing DMA descriptors/data and before issuing
/// DMA commands, so the device sees the updated data in physical memory.
#[cfg(target_arch = "aarch64")]
fn dma_cache_clean(ptr: *const u8, len: usize) {
    const CACHE_LINE: usize = 64;
    let start = ptr as usize & !(CACHE_LINE - 1);
    let end = (ptr as usize + len + CACHE_LINE - 1) & !(CACHE_LINE - 1);
    for addr in (start..end).step_by(CACHE_LINE) {
        unsafe {
            // Clean+Invalidate by VA to Point of Coherency — flush CPU cache
            // to RAM so the device sees the latest data, and invalidate so
            // subsequent reads re-fetch from RAM.
            core::arch::asm!("dc civac, {}", in(reg) addr, options(nostack));
        }
    }
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Invalidate a range of memory in CPU caches after a device DMA write.
///
/// Must be called after a DMA read completes and before the CPU reads
/// the DMA buffer, to ensure the CPU sees the device-written data.
#[cfg(target_arch = "aarch64")]
fn dma_cache_invalidate(ptr: *const u8, len: usize) {
    const CACHE_LINE: usize = 64;
    let start = ptr as usize & !(CACHE_LINE - 1);
    let end = (ptr as usize + len + CACHE_LINE - 1) & !(CACHE_LINE - 1);
    for addr in (start..end).step_by(CACHE_LINE) {
        unsafe {
            // Clean+Invalidate by VA to Point of Coherency.
            // On NC memory this is a no-op; the dsb sy after the loop provides
            // the actual ordering guarantee. On cacheable memory (fallback),
            // civac ensures stale cache lines are discarded.
            core::arch::asm!("dc civac, {}", in(reg) addr, options(nostack));
        }
    }
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// No-op cache maintenance on x86_64 (DMA coherent by default).
#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn dma_cache_clean(_ptr: *const u8, _len: usize) {}

/// No-op cache maintenance on x86_64 (DMA coherent by default).
#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn dma_cache_invalidate(_ptr: *const u8, _len: usize) {}

/// IDENTIFY DEVICE transfers a fixed 512-byte payload.
const IDENTIFY_BYTES: usize = 512;
const DMA_BUFFER_BYTES: usize = 64 * 1024;

/// Command timeout in seconds (matches Linux ata_internal_cmd_timeout).
const AHCI_TIMEOUT_SECS: u64 = 5;

#[cfg(target_arch = "aarch64")]
const AHCI_GICD_ISENABLER: usize = 0x100;
#[cfg(target_arch = "aarch64")]
const AHCI_GICD_ISPENDR: usize = 0x200;
#[cfg(target_arch = "aarch64")]
const AHCI_GICD_IPRIORITYR: usize = 0x400;
#[cfg(target_arch = "aarch64")]
const AHCI_GICD_IROUTER: usize = 0x6000;

/// Read the ARM64 generic timer counter (CNTPCT_EL0).
/// This is a free-running counter available at all times, independent of
/// whether the timer interrupt is configured.
#[cfg(target_arch = "aarch64")]
#[inline]
fn read_cntpct() -> u64 {
    let val: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntpct_el0", out(reg) val, options(nomem, nostack));
    }
    val
}

/// Read both CNTPCT_EL0 and CNTFRQ_EL0 (counter value and frequency).
#[cfg(target_arch = "aarch64")]
#[inline]
fn read_cntpct_and_freq() -> (u64, u64) {
    let cnt: u64;
    let freq: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntpct_el0", out(reg) cnt, options(nomem, nostack));
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
    }
    (cnt, freq)
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn read_cntpct() -> u64 {
    crate::time::tsc::read_tsc()
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn read_cntpct_and_freq() -> (u64, u64) {
    (read_cntpct(), crate::time::tsc::frequency_hz())
}

/// Maximum number of AHCI ports.
const MAX_PORTS: usize = 32;

/// Maximum number of command slots per port.
const MAX_CMD_SLOTS: usize = 32;

/// AHCI port register block size.
const PORT_REG_SIZE: usize = 0x80;

/// Whether AHCI has been initialized.
static AHCI_INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Global AHCI controller state.
static AHCI_CONTROLLER: SpinLock<Option<AhciController>> = SpinLock::new(None);

/// Virtual base address of the AHCI ABAR (for use in interrupt handler).
/// 0 = driver not yet initialised.
static AHCI_ABAR: AtomicU64 = AtomicU64::new(0);

/// The controller's Ports Implemented mask, for the interrupt handler.
static AHCI_PORTS_IMPLEMENTED: AtomicU32 = AtomicU32::new(0);

/// AHCI interrupt: ARM64 GIC SPI, x86 PIC line or x86 MSI vector. 0 = polling mode.
static AHCI_IRQ: AtomicU32 = AtomicU32::new(0);

/// Return the AHCI interrupt number, or 0 when no interrupt is registered.
pub fn ahci_irq() -> u32 {
    AHCI_IRQ.load(core::sync::atomic::Ordering::Acquire)
}

/// Whether the AHCI IRQ is edge-triggered (MSI) or level-triggered (wired).
/// For edge-triggered, the ISR must clear the SPI pending bit.
/// For level-triggered, clearing PORT_IS de-asserts the line; no SPI clear needed.
static AHCI_IRQ_EDGE: AtomicBool = AtomicBool::new(true);

/// Completion records for the command slots tracked by the driver.
static AHCI_COMPLETIONS: [[Completion; AHCI_MAX_CONCURRENT]; MAX_PORTS] =
    [const { [const { Completion::new() }; AHCI_MAX_CONCURRENT] }; MAX_PORTS];

/// Count ISR invocations (for diagnostic/timeout reporting).
static AHCI_ISR_COUNT: AtomicU32 = AtomicU32::new(0);
/// Count commands that fall back to PORT_CI polling instead of IRQ completion.
#[export_name = "ahci_polled_completion_count"]
pub static AHCI_POLLED_COMPLETION_COUNT: AtomicU64 = AtomicU64::new(0);
/// Count post-IRQ-registration commands that still fall back to PORT_CI polling.
#[export_name = "ahci_polled_post_registration_count"]
pub static AHCI_POLLED_POST_REGISTRATION_COUNT: AtomicU64 = AtomicU64::new(0);
/// Count post-IRQ-registration polls before the scheduler-sleep path is available.
#[export_name = "ahci_polled_post_reg_pre_scheduler"]
pub static AHCI_POLLED_POST_REG_PRE_SCHEDULER: AtomicU64 = AtomicU64::new(0);
/// Count post-IRQ-registration polls after the scheduler-sleep path is available.
#[export_name = "ahci_polled_post_reg_scheduler_running"]
pub static AHCI_POLLED_POST_REG_SCHEDULER_RUNNING: AtomicU64 = AtomicU64::new(0);
static AHCI_POLL_ATTRIB_EMITTED: AtomicBool = AtomicBool::new(false);
/// Hardware MPIDR Aff0 of the CPU that last ran the AHCI ISR (0xDEAD = never ran).
static AHCI_ISR_LAST_MPIDR: AtomicU64 = AtomicU64::new(0xDEAD);
/// Count commands issued via issue_cmd_slot0 (for diagnostic/timeout reporting).
static AHCI_CMD_COUNT: AtomicU32 = AtomicU32::new(0);
/// Serialize status acknowledgement and retirement against the timeout path.
/// On controllers without interrupts this also serializes command publication.
/// A poller must not carry sampled status across another poller's retirement
/// and the waiter's reuse of the slot. IRQ masking keeps a holder runnable;
/// IRQs and pollers skip a busy port. The timeout holder handles that command.
static PORT_POLL: [crate::irq_safe_mutex::IrqSafeMutex<()>; MAX_PORTS] =
    [const { crate::irq_safe_mutex::IrqSafeMutex::new(()) }; MAX_PORTS];
/// Error evidence saved before the ISR or poller acknowledges PxIS. The
/// completion token publishes this evidence to the waiter.
static PORT_ACKED_ERRORS: [AlignedAtomicU32; MAX_PORTS] =
    [const { AlignedAtomicU32::new(0) }; MAX_PORTS];
static PORT_ACKED_TFD: [AlignedAtomicU32; MAX_PORTS] =
    [const { AlignedAtomicU32::new(0) }; MAX_PORTS];

const PORT_READY: u8 = 0;
const PORT_STOPPING: u8 = 1;
const PORT_RESET_REQUIRED: u8 = 2;
const PORT_OFFLINE: u8 = 3;
const PORT_RECOVERY_QUEUED: u8 = 4;
static PORT_RECOVERY: [AtomicU8; MAX_PORTS] =
    [const { AtomicU8::new(PORT_READY) }; MAX_PORTS];

/// Per-port token for the command currently issued in slot 0. 0 = none.
static PORT_ACTIVE_CMD_NUM: [AlignedAtomicU32; MAX_PORTS] =
    [const { AlignedAtomicU32::new(0) }; MAX_PORTS];
/// Per-port bitmask of in-flight command slots, indexed by port number.
/// Bit N = slot N is currently in flight (PORT_CI bit N was set by us).
/// Written by setup_cmd_slot0 (sets bit), cleared by handle_interrupt.
/// AtomicU32 for lock-free access from the ISR.
static PORT_ACTIVE_MASK: [AlignedAtomicU32; MAX_PORTS] =
    [const { AlignedAtomicU32::new(0) }; MAX_PORTS];

/// Per-port ISR hit counter: incremented each time the ISR sees PORT_IS != 0 for a port.
static AHCI_ISR_PORT_HIT: [AlignedAtomicU32; MAX_PORTS] =
    [const { AlignedAtomicU32::new(0) }; MAX_PORTS];
/// Per-port empty-status global acknowledgements, inspectable through GDB.
static AHCI_ISR_STALE_ACK: [AlignedAtomicU32; MAX_PORTS] =
    [const { AlignedAtomicU32::new(0) }; MAX_PORTS];
/// Per-port completion hit counter: incremented each time the ISR calls complete() for a port.
static AHCI_ISR_COMPLETE_HIT: [AlignedAtomicU32; MAX_PORTS] =
    [const { AlignedAtomicU32::new(0) }; MAX_PORTS];
/// GIC system-register priority mask captured at the last ISR entry.
#[cfg(target_arch = "aarch64")]
static AHCI_ISR_LAST_PMR: AtomicU64 = AtomicU64::new(0);
/// PORT_IS value seen by the ISR for port 1 (last invocation that saw port 1 active).
static AHCI_LAST_ISR_PORT1_IS: AtomicU32 = AtomicU32::new(0);
/// cmd_num swapped from PORT_ACTIVE_CMD_NUM[1] (last ISR invocation for port 1).
static AHCI_LAST_ISR_PORT1_CMD_NUM: AtomicU32 = AtomicU32::new(0);
/// ELR_EL1 captured at AHCI ISR entry — the PC that was interrupted by the AHCI IRQ.
/// Shows what CPU 0 was doing when the AHCI SPI fired.
static AHCI_ISR_LAST_ELR: AtomicU64 = AtomicU64::new(0);
/// SPSR_EL1 captured at AHCI ISR entry — the saved PSTATE from before the AHCI IRQ.
/// Bits [9:6] = DAIF mask of the interrupted context.
static AHCI_ISR_LAST_SPSR: AtomicU64 = AtomicU64::new(0);
/// Last slot-0 command armed for IRQ completion.
static AHCI_LAST_ARMED_PORT: AtomicU32 = AtomicU32::new(u32::MAX);
static AHCI_LAST_ARMED_CMD: AtomicU32 = AtomicU32::new(0);
/// Last completion the ISR was about to publish.
static AHCI_LAST_ISR_COMPLETE_PORT: AtomicU32 = AtomicU32::new(u32::MAX);
static AHCI_LAST_ISR_COMPLETE_CMD: AtomicU32 = AtomicU32::new(0);
static AHCI_LAST_ISR_COMPLETE_WAITER: AtomicU64 = AtomicU64::new(0);
static AHCI_TIMEOUT_TRACE_DUMPED: AtomicBool = AtomicBool::new(false);

/// Per-port I/O serialisation lock.
///
/// Serialises transitions of `PORT_IO_OWNER` and short setup/finish
/// sections for slot-0 I/O on a port.
///
/// Unlike `AHCI_CONTROLLER` (which guards the controller struct) this lock is
/// granular to a single port, allowing future multi-port parallelism.
///
/// Its holder cannot be preempted. That also covers `setup_cmd_slot0`'s gap
/// between releasing `PORT_POLL` and restoring PxIE, where a tick held off
/// by the masked section is taken: an issuer switched out there leaves the
/// port's completion interrupt disabled (the R240 stall, DEV-61).
static PORT_IO_LOCK: [SpinLock<()>; MAX_PORTS] = [const { SpinLock::new(()) }; MAX_PORTS];

#[inline]
fn next_cmd_num() -> u32 {
    loop {
        let current = AHCI_CMD_COUNT.load(Ordering::Relaxed);
        let next = current.wrapping_add(1);
        let token = if next == 0 { 1 } else { next };
        if AHCI_CMD_COUNT
            .compare_exchange_weak(current, token, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return token;
        }
    }
}

/// Sleep-safe per-port ownership for slot-0 I/O.
///
/// `PORT_IO_LOCK` is a spin mutex, so it cannot be held across
/// `wait_cmd_slot0()`. Instead, the issuing thread sets the owner under the
/// port lock before touching slot 0 / DMA memory, drops the lock while it
/// sleeps, then re-acquires the lock for the finish step before clearing the
/// owner. Contenders wait outside the mutex until the full setup/wait/finish
/// sequence is retired.
static PORT_IO_OWNER: [AtomicU64; MAX_PORTS] = [const { AtomicU64::new(0) }; MAX_PORTS];
const OWNER_WITHOUT_TID: u64 = u64::MAX;

#[cfg(target_arch = "x86_64")]
use crate::per_cpu as io_cpu;
#[cfg(target_arch = "aarch64")]
use crate::per_cpu_aarch64 as io_cpu;

fn io_tid() -> Option<u64> {
    crate::arch_without_interrupts(|| io_cpu::current_thread().map(|thread| thread.id))
}

// A syscall holds the preemption brake. Spinning on an owner that sleeps for
// I/O prevents that owner from ever running to retire its request once every
// CPU is held by a spinning contender.
static PORT_IO_WAITERS: [crate::task::waitqueue::WaitQueueHead; MAX_PORTS] =
    [const { crate::task::waitqueue::WaitQueueHead::new() }; MAX_PORTS];

static PORT_WRITE_WAITERS: [AdmissionWait; MAX_PORTS] =
    [const { AdmissionWait::new() }; MAX_PORTS];

/// Acquire exclusive ownership of a port's slot-0 I/O lifecycle.
///
/// Returns with the port mutex held, the caller recorded as its owner, and
/// the caller's context, which picks how its commands are waited for. The
/// block I/O caller rule decides admission (`admission::decide`, design §6):
/// a sleeping caller parks for a busy port; early boot owns the controller
/// and is refused a port another thread owns; any other context is refused,
/// with a receipt, whatever the port's state.
fn begin_port_io(
    port: usize,
    read: bool,
) -> Result<(PortIoGuard, IoContext), (AhciReadError, u64)> {
    let deadline = {
        let (secs, nanos) = crate::time::get_monotonic_time_ns();
        (secs * 1_000_000_000 + nanos).saturating_add(AHCI_TIMEOUT_SECS * 1_000_000_000)
    };
    // Set once this writer has slept on the port's write waiters, so an exit
    // without the port passes the wake on (`pass_write_wake_on`).
    let mut woken_writer = false;
    loop {
        if read && crate::task::thread::current_wait_must_unwind() {
            return Err((AhciReadError::Interrupted, PORT_IO_OWNER[port].load(Ordering::Acquire)));
        }
        // The caller's context, read before the port lock is taken.
        let context = crate::task::park::context_inputs();
        let token_held = crate::task::park::early_boot_io_held();
        let guard = PORT_IO_LOCK[port].lock();
        let owner = PORT_IO_OWNER[port].load(Ordering::Acquire);
        let io = match admission::decide(context, token_held, owner) {
            Admission::Acquire(io) => io,
            Admission::Refuse(error) => {
                drop(guard);
                pass_write_wake_on(port, woken_writer);
                crate::task::park::record_io_refusal(crate::task::park_core::classify(context));
                return Err((error, owner));
            }
            Admission::Park => {
                drop(guard);
                let (secs, nanos) = crate::time::get_monotonic_time_ns();
                if secs * 1_000_000_000 + nanos >= deadline {
                    return Err((AhciReadError::AdmissionTimeout, owner));
                }
                park_for_port(port, read, owner, deadline)?;
                woken_writer = !read;
                continue;
            }
        };
        // A sleeping caller needs something to complete its commands on
        // this CPU: the controller's interrupt or this CPU's completion
        // poller (DEV-48(3)). A CPU without one is not ready: an error, never
        // a poll.
        if io == IoContext::Sleepable && !completion_ready_here() {
            drop(guard);
            pass_write_wake_on(port, woken_writer);
            return Err((AhciReadError::CompletionNotReady, owner));
        }
        // The overdue scan reads the start before the owner it belongs to.
        let (secs, nanos) = crate::time::get_monotonic_time_ns();
        PORT_OWNED_SINCE_NS[port].store(secs * 1_000_000_000 + nanos, Ordering::Release);
        PORT_IO_OWNER[port].store(io_tid().unwrap_or(OWNER_WITHOUT_TID), Ordering::Release);
        if PORT_RECOVERY[port].load(Ordering::Acquire) == PORT_READY {
            return Ok((guard, io));
        }
        // Keep logical ownership without holding a lock during recovery.
        drop(guard);
        let result = ensure_port_ready(AHCI_ABAR.load(Ordering::Relaxed), port);
        let guard = PORT_IO_LOCK[port].lock();
        if let Err(error) = result {
            end_port_io(port, guard);
            return Err((AhciReadError::Setup(error), 0));
        }
        return Ok((guard, io));
    }
}

/// Park a sleeping caller until the port's owner releases it. The park
/// releases the caller's baseline for the switch and restores it
/// (`task::park`). x86 syscall entry keeps IF clear; the switch enables
/// interrupts around HLT and the wait restores the entry mask, so IF is not a
/// prerequisite for parking. Each end returns to the admission check.
fn park_for_port(port: usize, read: bool, owner: u64, deadline: u64) -> Result<(), (AhciReadError, u64)> {
    use crate::task::park::{self, WaitEnd, WaitMode};
    if !read {
        // The owner releases the slot after command retirement or recovery.
        if !PORT_WRITE_WAITERS[port].wait(|| PORT_IO_OWNER[port].load(Ordering::Acquire) == 0) {
            return Err((AhciReadError::WaitPublication, owner));
        }
        let (secs, nanos) = crate::time::get_monotonic_time_ns();
        if secs * 1_000_000_000 + nanos >= deadline {
            pass_write_wake_on(port, true);
            return Err((AhciReadError::AdmissionTimeout, owner));
        }
        return Ok(());
    }
    match park::wait(
        &PORT_IO_WAITERS[port],
        || PORT_IO_OWNER[port].load(Ordering::Acquire) == 0,
        Some(deadline),
        WaitMode::Uninterruptible,
    ) {
        Ok(WaitEnd::Condition | WaitEnd::Woken | WaitEnd::Timeout | WaitEnd::Interrupted(_)) => Ok(()),
        Ok(WaitEnd::NoMemory | WaitEnd::Killed) => {
            if crate::task::thread::current_wait_must_unwind() {
                Err((AhciReadError::Interrupted, owner))
            } else {
                // The waiter entry is gone. Let the port owner run and
                // retry admission within the original deadline.
                crate::block::cache_kernel::park_for_wait_retry();
                Ok(())
            }
        }
        // The context changed between the decision and the wait; the
        // decision refuses it on the next pass.
        Err(_) => Ok(()),
    }
}

/// A release wakes one writer. A woken writer that leaves admission without
/// taking the port (a deadline, a refusal, no completion source on its CPU)
/// passes that wake on while the port is free, so the next writer does not
/// sleep with no owner left to release it.
fn pass_write_wake_on(port: usize, woken: bool) {
    if woken && PORT_IO_OWNER[port].load(Ordering::Acquire) == 0 {
        PORT_WRITE_WAITERS[port].wake_one();
    }
}

#[inline]
fn end_port_io(port: usize, port_guard: PortIoGuard) {
    PORT_IO_OWNER[port].store(0, Ordering::Release);
    drop(port_guard);
    PORT_WRITE_WAITERS[port].wake_one();
    PORT_IO_WAITERS[port].wake_up_one();
}

fn write_admission_error((error, _): (AhciReadError, u64)) -> BlockError {
    match error {
        AhciReadError::AdmissionTimeout => BlockError::Timeout,
        // The caller rule's refusals (design §6) surface as EIO.
        AhciReadError::NotSleepable | AhciReadError::EarlyBootPortOwned | AhciReadError::CompletionNotReady => {
            BlockError::AhciRead(error)
        }
        _ => BlockError::DeviceNotReady,
    }
}

// One pending receipt per port. Posting uses fixed storage and leaves serial
// output to the notice drain. Keep the first failure while its record is busy.
static READ_FAILURES: [crate::log_notice::Record; MAX_PORTS] =
    [const { crate::log_notice::Record::new() }; MAX_PORTS];
static NEXT_READ_REQUEST: AtomicU64 = AtomicU64::new(1);

struct ReadRequest {
    port: usize,
    sector: u64,
}

impl ReadRequest {
    fn new(port: usize, sector: u64) -> Self {
        Self { port, sector }
    }

    #[cold]
    fn failed(&self, error: AhciReadError, owner: u64, command_token: Option<u32>) -> BlockError {
        // Pre-issue requests have no hardware token. Give each failed read
        // its own identifier without touching the command counter.
        let token = NEXT_READ_REQUEST.fetch_add(1, Ordering::Relaxed);
        let (tid, preempt_count, fatal) = crate::arch_without_interrupts(|| {
            let tid = io_cpu::current_thread().map(|thread| thread.id);
            let fatal = crate::task::thread::current_kill_pending() || crate::syscall::fatal_signal_pending();
            (tid, io_cpu::preempt_count(), fatal || error == AhciReadError::Interrupted)
        });
        READ_FAILURES[self.port].post_again(format_args!(
            "AHCI_READ_FAILURE phase={} error={error:?} tid={tid:?} preempt_count={preempt_count} fatal_signal_pending={fatal} port={} port_owner={owner} sector={} token={token} command_token={command_token:?}",
            error.phase(), self.port, self.sector,
        ));
        BlockError::AhciRead(error)
    }
}

// =============================================================================
// HBA Generic Host Control Registers (offset from ABAR)
// =============================================================================

/// Host Capabilities
const HBA_CAP: usize = 0x00;
/// Global Host Control
const HBA_GHC: usize = 0x04;
/// Interrupt Status
const HBA_IS: usize = 0x08;
/// Ports Implemented
const HBA_PI: usize = 0x0C;
/// Version
const HBA_VS: usize = 0x10;

/// CAP.SSS: the HBA supports staggered spin-up (AHCI 1.3.1, 3.1.1).
#[cfg(target_arch = "x86_64")]
const CAP_SSS: u32 = 1 << 27;

/// GHC bits
const GHC_HR: u32 = 1 << 0; // HBA Reset
const GHC_IE: u32 = 1 << 1; // Interrupt Enable
const GHC_AE: u32 = 1 << 31; // AHCI Enable

// =============================================================================
// Port Registers (offset from ABAR + 0x100 + port * 0x80)
// =============================================================================

/// Command List Base Address (low)
const PORT_CLB: usize = 0x00;
/// Command List Base Address (high)
const PORT_CLBU: usize = 0x04;
/// FIS Base Address (low)
const PORT_FB: usize = 0x08;
/// FIS Base Address (high)
const PORT_FBU: usize = 0x0C;
/// Interrupt Status
const PORT_IS: usize = 0x10;
/// Interrupt Enable
const PORT_IE: usize = 0x14;
/// Command and Status
const PORT_CMD: usize = 0x18;
/// Task File Data
const PORT_TFD: usize = 0x20;
/// Signature
const PORT_SIG: usize = 0x24;
/// SATA Status (SCR0: SStatus)
const PORT_SSTS: usize = 0x28;
/// SATA Control (SCR2: SControl)
const PORT_SCTL: usize = 0x2C;
/// SATA Error (SCR1: SError)
const PORT_SERR: usize = 0x30;
/// SATA Active
const PORT_SACT: usize = 0x34;
/// Command Issue
const PORT_CI: usize = 0x38;

/// PORT_CMD bits
const PORT_CMD_ST: u32 = 1 << 0; // Start
#[cfg(target_arch = "x86_64")]
const PORT_CMD_SUD: u32 = 1 << 1; // Spin-Up Device
#[cfg(target_arch = "x86_64")]
const PORT_CMD_POD: u32 = 1 << 2; // Power On Device (read-only 1 without cold presence detection)
const PORT_CMD_FRE: u32 = 1 << 4; // FIS Receive Enable
const PORT_CMD_FR: u32 = 1 << 14; // FIS Receive Running
const PORT_CMD_CR: u32 = 1 << 15; // Command List Running

/// PORT_TFD bits
const PORT_TFD_BSY: u32 = 1 << 7; // Busy
const PORT_TFD_DF: u32 = 1 << 5; // Device fault
const PORT_TFD_DRQ: u32 = 1 << 3; // Data Request
const PORT_TFD_ERR: u32 = 1; // Task file error

/// PxIS interrupt status bits (AHCI 1.3.1, section 3.3.5)
const PORT_IRQ_D2H_REG_FIS: u32 = 1 << 0; // D2H Register FIS received (command complete)
const PORT_IRQ_PIO_FIS: u32 = 1 << 1; // PIO Setup FIS received
const PORT_IRQ_DMA_FIS: u32 = 1 << 2; // DMA Setup FIS received
const PORT_IRQ_SDB_FIS: u32 = 1 << 3; // Set Device Bits FIS received
const PORT_IRQ_UNK_FIS: u32 = 1 << 4; // Unknown FIS received
const PORT_IRQ_SG_DONE: u32 = 1 << 5; // Descriptor processed
const PORT_IRQ_CONNECT: u32 = 1 << 6; // Port connect change
const PORT_IRQ_DMPS: u32 = 1 << 7; // Device mechanical presence
const PORT_IRQ_PHYRDY: u32 = 1 << 22; // PhyRdy changed
const PORT_IRQ_BAD_PMP: u32 = 1 << 23; // Bad PMP status
const PORT_IRQ_OVERFLOW: u32 = 1 << 24; // Overflow status
const PORT_IRQ_IF_NONFATAL: u32 = 1 << 26; // Interface non-fatal error
const PORT_IRQ_IF_ERR: u32 = 1 << 27; // Interface fatal error
const PORT_IRQ_HBUS_DATA_ERR: u32 = 1 << 28; // Host bus data error
const PORT_IRQ_HBUS_ERR: u32 = 1 << 29; // Host bus fatal error
const PORT_IRQ_TF_ERR: u32 = 1 << 30; // Task file error (TFES)
const PORT_IRQ_FREEZE: u32 = PORT_IRQ_HBUS_ERR
    | PORT_IRQ_IF_ERR
    | PORT_IRQ_CONNECT
    | PORT_IRQ_PHYRDY
    | PORT_IRQ_UNK_FIS
    | PORT_IRQ_BAD_PMP;
const PORT_IRQ_ERROR: u32 = PORT_IRQ_FREEZE
    | PORT_IRQ_TF_ERR
    | PORT_IRQ_HBUS_DATA_ERR
    | PORT_IRQ_IF_NONFATAL
    | PORT_IRQ_OVERFLOW;

/// FIS interrupts that identify a candidate for command retirement. PxCI
/// determines whether a non-queued command has actually completed.
const PORT_IRQ_COMPLETE: u32 = PORT_IRQ_D2H_REG_FIS | PORT_IRQ_PIO_FIS | PORT_IRQ_SDB_FIS;
const PORT_IRQ_ENABLE: u32 = PORT_IRQ_COMPLETE | PORT_IRQ_ERROR;

/// SATA Status (SSTS) - device detection
const SSTS_DET_MASK: u32 = 0x0F;
/// PxSCTL.DET: 1 performs interface initialization (COMRESET), 0 ends it (AHCI 1.3.1, 3.3.11).
const SCTL_DET_MASK: u32 = 0x0F;
const SCTL_DET_COMRESET: u32 = 0x01;
const SSTS_DET_PRESENT: u32 = 0x03; // Device detected, Phy communication established

/// Device signatures
const SIG_SATA: u32 = 0x00000101; // SATA drive
const SIG_ATAPI: u32 = 0xEB140101; // SATAPI device

// =============================================================================
// FIS Types
// =============================================================================

/// Host to Device FIS type
const FIS_TYPE_REG_H2D: u8 = 0x27;

// =============================================================================
// ATA Commands
// =============================================================================

/// IDENTIFY DEVICE
const ATA_CMD_IDENTIFY: u8 = 0xEC;
/// READ DMA EXT (48-bit LBA)
const ATA_CMD_READ_DMA_EXT: u8 = 0x25;
/// WRITE DMA EXT (48-bit LBA)
const ATA_CMD_WRITE_DMA_EXT: u8 = 0x35;
/// FLUSH CACHE EXT
const ATA_CMD_FLUSH_EXT: u8 = 0xEA;

// =============================================================================
// DMA Memory Structures
// =============================================================================

/// Command List entry (Command Header) - 32 bytes each, 32 per port.
#[repr(C, packed)]
struct CmdHeader {
    /// DW0: Command FIS length (bits 4:0), ATAPI (bit 5), Write (bit 6), Prefetchable (bit 7)
    ///      Reset (bit 8), BIST (bit 9), Clear BSY on R_OK (bit 10), Port Multiplier (15:12)
    ///      PRDTL (31:16) = Physical Region Descriptor Table Length
    dw0: u32,
    /// DW1: Physical Region Descriptor Byte Count (bytes transferred)
    prdbc: u32,
    /// DW2: Command Table Descriptor Base Address (low)
    ctba: u32,
    /// DW3: Command Table Descriptor Base Address (high)
    ctbau: u32,
    /// DW4-7: Reserved
    _reserved: [u32; 4],
}

/// Physical Region Descriptor Table entry - 16 bytes.
#[repr(C, packed)]
struct PrdtEntry {
    /// Data Base Address (low)
    dba: u32,
    /// Data Base Address (high)
    dbau: u32,
    /// Reserved
    _reserved: u32,
    /// Data Byte Count (bits 21:0) and Interrupt on Completion (bit 31)
    dbc: u32,
}

/// Host to Device FIS (Register) - 20 bytes.
#[repr(C, packed)]
struct FisRegH2d {
    /// FIS type (0x27)
    fis_type: u8,
    /// Port multiplier (bits 3:0), reserved (bits 6:4), C bit (bit 7) = command/control
    pmport_c: u8,
    /// Command register
    command: u8,
    /// Feature register (low)
    featurel: u8,
    /// LBA low
    lba0: u8,
    /// LBA mid
    lba1: u8,
    /// LBA high
    lba2: u8,
    /// Device register
    device: u8,
    /// LBA low (exp)
    lba3: u8,
    /// LBA mid (exp)
    lba4: u8,
    /// LBA high (exp)
    lba5: u8,
    /// Feature register (high)
    featureh: u8,
    /// Count (low)
    countl: u8,
    /// Count (high)
    counth: u8,
    /// Isochronous Command Completion
    icc: u8,
    /// Control register
    control: u8,
    /// Reserved
    _reserved: [u8; 4],
}

/// Command Table - contains the Command FIS and PRDT entries.
/// 8 PRDT entries support up to 128 sectors (64KB) per command.
#[repr(C, align(128))]
struct CmdTable {
    /// Command FIS (up to 64 bytes)
    cfis: [u8; 64],
    /// ATAPI Command (16 bytes)
    acmd: [u8; 16],
    /// Reserved (48 bytes)
    _reserved: [u8; 48],
    /// PRDT entries (8 entries, sufficient for up to 128-sector reads)
    prdt: [PrdtEntry; 8],
}

/// Received FIS structure - 256 bytes per port.
#[repr(C, align(256))]
struct ReceivedFis {
    data: [u8; 256],
}

/// Per-port DMA memory allocation.
///
/// All memory must be physically contiguous and accessible via DMA.
/// We use static allocations with known physical addresses.
///
/// The 64KB DMA buffer per slot supports multi-sector reads of up to 128
/// sectors via read_sectors().  Single-sector callers (read_sector) use
/// slot 0 with count=1 and copy only the first 512 bytes out.
///
/// `AHCI_MAX_CONCURRENT` slots are allocated; only slot 0 is used today
/// but the structure is ready for multi-slot NCQ later.
#[repr(C, align(4096))]
struct PortDmaMem {
    /// Command list (32 headers × 32 bytes = 1024 bytes)
    cmd_list: [CmdHeader; MAX_CMD_SLOTS],
    /// Received FIS area
    received_fis: ReceivedFis,
    /// Command tables, one per slot (slot 0 is the only active slot)
    cmd_tables: [CmdTable; AHCI_MAX_CONCURRENT],
    /// DMA buffers for sector I/O, one per slot.
    dma_bufs: [[u8; DMA_BUFFER_BYTES]; AHCI_MAX_CONCURRENT],
}

/// Number of concurrent command slots per port. Slot 0 is the only active
/// slot for now; the array layout is ready for multi-slot NCQ later.
const AHCI_MAX_CONCURRENT: usize = 4;

/// DMA memory for up to 4 attached ports, indexed by `AhciPort::dma_index`
/// rather than by port number: a controller may implement any of its 32 ports.
/// These are page-aligned for DMA safety.
const MAX_DMA_PORTS: usize = 4;
static PORT_DMA: SpinLock<[Option<&'static mut PortDmaMem>; MAX_DMA_PORTS]> =
    SpinLock::new([const { None }; MAX_DMA_PORTS]);

// We use a static array for DMA memory so we know the physical addresses.
#[repr(C, align(4096))]
#[cfg(target_arch = "aarch64")]
struct PortDmaStorage {
    ports: [PortDmaMem; MAX_DMA_PORTS],
}

#[cfg(target_arch = "aarch64")]
#[link_section = ".dma"]
static mut DMA_STORAGE: PortDmaStorage = unsafe { core::mem::zeroed() };

// =============================================================================
// AHCI Controller
// =============================================================================

/// AHCI controller state.
struct AhciController {
    /// Virtual base address of the HBA registers (ABAR via HHDM)
    abar_virt: u64,
    /// Number of command slots supported
    num_cmd_slots: u32,
    /// Bitmask of implemented ports
    ports_implemented: u32,
    /// Port states
    ports: [Option<AhciPort>; MAX_PORTS],
}

/// Per-port state.
struct AhciPort {
    /// Port number (0-31)
    port_num: usize,
    /// SATA geometry validated before the block device is exposed.
    geometry: Option<geometry::Identify>,
    /// DMA memory index in PORT_DMA
    dma_index: usize,
}

/// AHCI device type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeviceType {
    Sata,
    Atapi,
    Unknown,
}

// =============================================================================
// Register Access Helpers
// =============================================================================

#[inline]
fn hba_read(abar: u64, offset: usize) -> u32 {
    unsafe { core::ptr::read_volatile((abar + offset as u64) as *const u32) }
}

#[inline]
fn hba_write(abar: u64, offset: usize, value: u32) {
    unsafe { core::ptr::write_volatile((abar + offset as u64) as *mut u32, value) }
}

/// MMIO read with post-load barrier (ARM64 readl semantics).
/// Use at completion checkpoints, not in hot polling loops.
#[inline]
#[cfg(target_arch = "aarch64")]
fn hba_read_barrier(abar: u64, offset: usize) -> u32 {
    let val = unsafe { core::ptr::read_volatile((abar + offset as u64) as *const u32) };
    unsafe {
        core::arch::asm!("dsb ld", options(nostack, preserves_flags));
    }
    val
}

/// MMIO write with pre-store barrier (ARM64 writel semantics).
/// Use when Normal memory stores must be visible before the MMIO write.
#[inline]
#[cfg(target_arch = "aarch64")]
fn hba_write_barrier(abar: u64, offset: usize, value: u32) {
    unsafe {
        core::arch::asm!("dsb st", options(nostack, preserves_flags));
    }
    unsafe { core::ptr::write_volatile((abar + offset as u64) as *mut u32, value) }
}

#[inline]
fn port_base(abar: u64, port: usize) -> u64 {
    abar + 0x100 + (port as u64) * PORT_REG_SIZE as u64
}

#[inline]
fn port_read(abar: u64, port: usize, offset: usize) -> u32 {
    hba_read(port_base(abar, port), offset)
}

#[inline]
fn port_write(abar: u64, port: usize, offset: usize, value: u32) {
    hba_write(port_base(abar, port), offset, value)
}

/// Acknowledge a port interrupt with the ordering AHCI expects.
///
/// `PORT_IS` must be cleared before the matching `HBA_IS` bit. On ARM64 we
/// also need those MMIO writes to drain before returning, otherwise a
/// level-triggered line can remain effectively asserted into the next command
/// issue or EOI window and collapse a later completion interrupt.
#[inline]
fn ack_port_interrupt(abar: u64, port: usize, port_is: u32) {
    if port_is != 0 {
        // PxIS.PCS, PRCS and UFS are cleared through their PxSERR sources.
        let serr = ((port_is & PORT_IRQ_CONNECT != 0) as u32) << 26
            | ((port_is & PORT_IRQ_UNK_FIS != 0) as u32) << 25
            | ((port_is & PORT_IRQ_PHYRDY != 0) as u32) << 16;
        if serr != 0 {
            port_write(abar, port, PORT_SERR, serr);
        }
        port_write(abar, port, PORT_IS, port_is);
    }

    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }

    hba_write(abar, HBA_IS, 1u32 << (port as u32));

    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Preserve the interrupt status and the device's task-file error before W1C.
fn save_command_errors(port: usize, port_is: u32, tfd: u32) {
    PORT_ACKED_ERRORS[port].fetch_or(port_is & PORT_IRQ_ERROR, Ordering::Relaxed);
    if tfd & (PORT_TFD_ERR | PORT_TFD_DF) != 0 {
        PORT_ACKED_TFD[port].store(tfd, Ordering::Relaxed);
    }
}

fn command_receipt(abar: u64, port: usize) -> CommandReceipt {
    let ci = port_read(abar, port, PORT_CI);
    let saved_tfd = PORT_ACKED_TFD[port].load(Ordering::Relaxed);
    CommandReceipt {
        port_is: PORT_ACKED_ERRORS[port].load(Ordering::Relaxed) | port_read(abar, port, PORT_IS),
        tfd: if saved_tfd != 0 { saved_tfd } else { port_read(abar, port, PORT_TFD) },
        ci,
    }
}

struct CommandReceipt {
    port_is: u32,
    tfd: u32,
    ci: u32,
}

impl CommandReceipt {
    fn validate(&self) -> Result<(), &'static str> {
        if self.port_is & PORT_IRQ_ERROR != 0 || self.tfd & (PORT_TFD_ERR | PORT_TFD_DF) != 0 {
            return Err("AHCI: command error status");
        }
        if self.ci & 1 != 0 || self.tfd & (PORT_TFD_BSY | PORT_TFD_DRQ) != 0 {
            return Err("AHCI: command still active");
        }
        Ok(())
    }
}

/// PxCI also clears when ST is turned off. CR must be clear before that
/// change is evidence that the command engine has stopped touching DMA memory.
fn port_quiescent(abar: u64, port: usize) -> bool {
    port_read(abar, port, PORT_CMD) & (PORT_CMD_ST | PORT_CMD_CR) == 0
        && port_read(abar, port, PORT_CI) == 0
        && port_read(abar, port, PORT_SACT) == 0
}

fn link_ready(abar: u64, port: usize) -> bool {
    port_read(abar, port, PORT_SSTS) & SSTS_DET_MASK == SSTS_DET_PRESENT
        && port_read(abar, port, PORT_TFD) & (PORT_TFD_BSY | PORT_TFD_DRQ) == 0
}

fn wait_for_recovery(ticks: u64, ready: impl Fn() -> bool) -> bool {
    let start = read_cntpct();
    loop {
        if ready() {
            return true;
        }
        if read_cntpct().wrapping_sub(start) >= ticks {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// Called before DMA setup while the caller owns the port.
#[cold]
fn ensure_port_ready(abar: u64, port: usize) -> Result<(), &'static str> {
    match PORT_RECOVERY[port].load(Ordering::Acquire) {
        PORT_READY => Ok(()),
        PORT_OFFLINE => Err("AHCI: port offline after failed recovery"),
        PORT_RECOVERY_QUEUED => Err("AHCI: port recovery pending"),
        state => recover_stopped_port(abar, port, state),
    }
}

/// AHCI 1.3.1 sections 6.2.2.1 and 10.4.2. Keep the port unavailable
/// throughout the stop and optional reset, with no lock held across a wait.
#[cold]
fn recover_stopped_port(abar: u64, port: usize, state: u8) -> Result<(), &'static str> {
    let ready = || port_quiescent(abar, port) && link_ready(abar, port);
    let mut reset = false;
    let needs_reset = state == PORT_RESET_REQUIRED;
    if !crate::arch_interrupts_enabled() {
        if needs_reset || !ready() {
            return Err("AHCI: port recovery pending");
        }
    } else if needs_reset || !ready() {
        let (_, freq) = read_cntpct_and_freq();
        // Allow 500 ms for the HBA to stop before attempting a port reset.
        let stopped = wait_for_recovery(freq.div_ceil(2), || port_quiescent(abar, port));
        if port_read(abar, port, PORT_CMD) & PORT_CMD_ST != 0 {
            PORT_RECOVERY[port].store(PORT_OFFLINE, Ordering::Release);
            return Err("AHCI: port did not clear ST");
        }
        if needs_reset || !stopped || !link_ready(abar, port) {
            let control = port_read(abar, port, PORT_SCTL) & !SCTL_DET_MASK;
            let serr = port_read(abar, port, PORT_SERR);
            port_write(abar, port, PORT_SERR, serr);
            port_write(abar, port, PORT_SCTL, control | SCTL_DET_COMRESET);
            let _ = port_read(abar, port, PORT_SCTL);
            wait_for_recovery(freq.div_ceil(1000), || false);
            port_write(abar, port, PORT_SCTL, control);
            reset = true;
            if !wait_for_recovery(freq.saturating_mul(AHCI_TIMEOUT_SECS), ready) {
                PORT_RECOVERY[port].store(PORT_OFFLINE, Ordering::Release);
                return Err("AHCI: port did not quiesce or link did not return");
            }
        }
    }

    let _status_guard = PORT_POLL[port].lock();
    // This is the last check before restarting. FRE remains enabled throughout
    // recovery; the controller retains the same received-FIS area.
    if !ready() {
        PORT_RECOVERY[port].store(PORT_OFFLINE, Ordering::Release);
        return Err("AHCI: port lost quiescence before restart");
    }
    let serr = port_read(abar, port, PORT_SERR);
    port_write(abar, port, PORT_SERR, serr);
    ack_port_interrupt(abar, port, port_read(abar, port, PORT_IS));
    let cmd = port_read(abar, port, PORT_CMD);
    port_write(abar, port, PORT_CMD, cmd | PORT_CMD_ST);
    drop(_status_guard);
    port_write(abar, port, PORT_IE, PORT_IRQ_ENABLE);
    if reset {
        if let Err(error) = revalidate_after_reset(abar, port) {
            // Quarantine this attachment. A failed IDENTIFY may still own DMA.
            let _status_guard = PORT_POLL[port].lock();
            port_write(abar, port, PORT_IE, 0);
            let cmd = port_read(abar, port, PORT_CMD);
            port_write(abar, port, PORT_CMD, cmd & !PORT_CMD_ST);
            PORT_ACTIVE_MASK[port].store(0, Ordering::Release);
            PORT_ACTIVE_CMD_NUM[port].store(0, Ordering::Release);
            PORT_RECOVERY[port].store(PORT_OFFLINE, Ordering::Release);
            return Err(error);
        }
    }
    PORT_RECOVERY[port].store(PORT_READY, Ordering::Release);
    Ok(())
}

/// The recovery state keeps admission closed while this command runs.
fn revalidate_after_reset(abar: u64, port: usize) -> Result<(), &'static str> {
    // Classified before the controller lock, which raises the depth.
    let io = own_command_io();
    let (expected, token) = {
        let controller = AHCI_CONTROLLER.lock();
        let Some(controller) = controller.as_ref() else {
            // Initial probe has no published attachment to revalidate.
            return Ok(());
        };
        let attached = controller.ports[port].as_ref().ok_or("AHCI: no attached port")?;
        let expected = attached.geometry.ok_or("AHCI: no attached disk geometry")?;
        (expected, controller.setup_identify(port, attached.dma_index, io?)?)
    };
    // Use the same completion receipt without recursively recovering an
    // IDENTIFY failure while the port is already recovering.
    wait_cmd_slot0_inner(&token)?;
    command_receipt(abar, port).validate()?;
    if read_prdbc(token.dma_index)? != token.expected_bytes {
        return Err("AHCI: incomplete IDENTIFY after reset");
    }
    let (actual, _, _) = finish_identify(token.dma_index)?;
    if !expected.matches_after_reset(actual) {
        return Err("AHCI: attachment identity or geometry changed after reset");
    }
    Ok(())
}

#[cold]
fn recover_failed_command(abar: u64, port: usize, force_reset: bool) {
    let state = if force_reset { PORT_RESET_REQUIRED } else { PORT_STOPPING };
    {
        let _status_guard = PORT_POLL[port].lock();
        PORT_RECOVERY[port].store(state, Ordering::Release);
        PORT_ACTIVE_MASK[port].store(0, Ordering::Release);
        PORT_ACTIVE_CMD_NUM[port].store(0, Ordering::Release);
        port_write(abar, port, PORT_IE, 0);
        let cmd = port_read(abar, port, PORT_CMD);
        port_write(abar, port, PORT_CMD, cmd & !PORT_CMD_ST);
    }
    if recover_stopped_port(abar, port, state).is_err()
        && PORT_RECOVERY[port].load(Ordering::Acquire) == state
    {
        defer_port_recovery(abar, port, state);
    }
}

/// A masked caller can stop the engine but can't wait for hardware. Hand
/// recovery to an IRQ-enabled worker if the scheduler is ready. Early boot
/// leaves the port quarantined for the next unmasked owner.
#[cold]
fn defer_port_recovery(abar: u64, port: usize, state: u8) {
    use crate::task::park::{AtomicReason, ParkContext};
    use crate::task::workqueue::{schedule_work, Work};

    // A thread context the scheduler dispatches, as the park contract
    // classifies it (`task::park::context`), masked or not: this caller may
    // be the masked one. Interrupt context, idle, early boot and a context
    // holding levels beyond its baseline leave the port quarantined.
    if !matches!(
        crate::task::park::context(),
        ParkContext::Sleepable | ParkContext::Atomic(AtomicReason::IrqsMasked)
    ) {
        return;
    }
    PORT_RECOVERY[port].store(PORT_RECOVERY_QUEUED, Ordering::Release);
    let work = Work::new(move || {
        let _ = recover_stopped_port(abar, port, state);
    }, "ahci-port-recovery");
    if !schedule_work(work) {
        PORT_RECOVERY[port].store(state, Ordering::Release);
    }
}

// =============================================================================
// Command Token + Wait
// =============================================================================

/// How a command's completion is waited for (design §6, "Completion mode").
/// The issuing context and the controller decide it, not a guess about the
/// caller: early boot polls the port; a sleeping caller parks on the
/// command's completion, which the interrupt completes or, on a controller
/// whose completions raise no interrupt this kernel takes, this CPU's
/// completion poller.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitBy {
    EarlyBootPoll,
    Interrupt,
    Poller,
}

/// Token returned by `setup_cmd_slot0` that encodes the wait mode.
/// Pass to `wait_cmd_slot0` after releasing any locks.
struct CmdToken {
    port: usize,
    cmd_num: u32,
    dma_index: usize,
    expected_bytes: u32,
    has_irq: bool,
    wait_by: WaitBy,
}

#[derive(Clone, Copy)]
struct TimeoutRegisters {
    ci: u32,
    port_is: u32,
    tfd: u32,
    hba_is: u32,
    acked_errors: u32,
}

#[cold]
fn resolve_wait_timeout(abar: u64, port: usize, cmd_num: u32) -> Result<(), &'static str> {
    #[cfg(target_arch = "x86_64")]
    let delivery = timeout_msi::request(cmd_num);
    let (regs, recovered) = {
        let _port_guard = PORT_IO_LOCK[port].lock();
        let _status_guard = PORT_POLL[port].lock();
        // AHCI 1.3.1, 3.3.14 and 5.3.8.2: the HBA updates the transfer
        // count and clears CI on completion. Read CI before error status.
        let regs = TimeoutRegisters {
            ci: port_read(abar, port, PORT_CI),
            port_is: port_read(abar, port, PORT_IS),
            tfd: port_read(abar, port, PORT_TFD),
            hba_is: hba_read(abar, HBA_IS),
            acked_errors: PORT_ACKED_ERRORS[port].load(Ordering::Relaxed),
        };
        let completion = &AHCI_COMPLETIONS[port][0];
        let done = completion.done.load(Ordering::Acquire) == cmd_num;
        let armed = PORT_ACTIVE_MASK[port].load(Ordering::Acquire) & 1 != 0;
        let recovered = (armed || done)
            && regs.ci & 1 == 0
            && (regs.port_is | regs.acked_errors) & PORT_IRQ_ERROR == 0
            && regs.tfd & (PORT_TFD_BSY | PORT_TFD_DF | PORT_TFD_DRQ | PORT_TFD_ERR) == 0
            && PORT_ACKED_TFD[port].load(Ordering::Relaxed) == 0
            && port_read(abar, port, PORT_CMD) & PORT_CMD_ST != 0;

        if armed {
            // The ISR can have skipped this port while we held the lock.
            PORT_ACTIVE_MASK[port].fetch_and(!1, Ordering::AcqRel);
            if recovered {
                ack_port_interrupt(abar, port, regs.port_is);
                // Read behind the posted W1Cs before permitting slot reuse.
                let _ = hba_read(abar, HBA_IS);
                if PORT_ACTIVE_CMD_NUM[port].load(Ordering::Relaxed) == cmd_num {
                    completion.complete(cmd_num);
                }
            }
            PORT_ACTIVE_CMD_NUM[port].store(0, Ordering::Release);
        }
        (regs, recovered)
    };

    #[cfg(target_arch = "x86_64")]
    timeout_msi::report(port, cmd_num, delivery, regs);
    if recovered {
        record_lost_notification(port, cmd_num, regs);
        Ok(())
    } else {
        dump_timeout_state_free(port, cmd_num, Some(regs));
        Err("AHCI: command timeout")
    }
}

#[cold]
fn record_lost_notification(port: usize, cmd_num: u32, regs: TimeoutRegisters) {
    trace_command_event(port, cmd_num, 0, EventKind::Timeout,
        regs.ci, regs.port_is, regs.tfd, regs.hba_is);
    LOST_NOTIFICATIONS[port].post_again(format_args!(
        "AHCI_LOST_NOTIFICATION port={port} token={cmd_num} CI={:#x} IS={:#x} TFD={:#x} HBA_IS={:#x}",
        regs.ci, regs.port_is, regs.tfd, regs.hba_is,
    ));
}

// =============================================================================
// Overdue commands (DEV-61(2b))
// =============================================================================
//
// Before DEV-61 a command's deadline was its waiter's own wait. On the R240
// the waiter (tid 26, behind a thread spinning on its CPU) could not run,
// and its finished command stayed unretired and unreported for 460 s. The scan
// below runs on a kernel thread of its own, off the waiter's CPU, once a
// second: it retires an armed command the HBA has finished, as the interrupt
// handler would, once the waiter's deadline and a grace have passed; it
// reports a command still running, whose stop and reset stay with its owner
// (AHCI 1.3.1, 6.2.2.1), because only the owner may wait for the port; and it
// reports an owner that has held the port for three deadlines.

/// How long past its waiter's deadline an armed command may stay unretired
/// before the scan takes it: the waiter's own timeout acts first.
#[cfg(target_arch = "x86_64")]
const OVERDUE_GRACE_NS: u64 = 1_000_000_000;
/// A port owned this long is reported: a command's wait, the stop and reset,
/// and the IDENTIFY after it each take up to `AHCI_TIMEOUT_SECS`.
#[cfg(target_arch = "x86_64")]
const OWNER_STALL_NS: u64 = 3 * AHCI_TIMEOUT_SECS * 1_000_000_000;

/// When each port's armed command was issued (monotonic ns).
static PORT_ARMED_AT_NS: [AtomicU64; MAX_PORTS] = [const { AtomicU64::new(0) }; MAX_PORTS];
/// When each port's owner took it, written before the owner is published.
static PORT_OWNED_SINCE_NS: [AtomicU64; MAX_PORTS] = [const { AtomicU64::new(0) }; MAX_PORTS];
/// The last token reported overdue, so each is reported once. Set only after
/// its notice posts: a record still holding its last line refuses a new one,
/// and the next pass tries again. Only the scan's one thread writes these.
#[cfg(target_arch = "x86_64")]
static PORT_OVERDUE_REPORTED: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
/// The last ownership (by its start) reported stalled, set as above.
#[cfg(target_arch = "x86_64")]
static PORT_STALL_REPORTED: [AtomicU64; MAX_PORTS] = [const { AtomicU64::new(0) }; MAX_PORTS];
#[cfg(target_arch = "x86_64")]
static OVERDUE_NOTICES: [crate::log_notice::Record; MAX_PORTS] =
    [const { crate::log_notice::Record::new() }; MAX_PORTS];
#[cfg(target_arch = "x86_64")]
static STALL_NOTICES: [crate::log_notice::Record; MAX_PORTS] =
    [const { crate::log_notice::Record::new() }; MAX_PORTS];

#[cfg(target_arch = "x86_64")]
fn monotonic_ns() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    secs.saturating_mul(1_000_000_000).saturating_add(nanos)
}

/// One pass of the overdue scan at `now_ns`. Returns how many commands it
/// retired. Lock-free but for `PORT_POLL`, which it only tries: the ISR or
/// the waiter's timeout holding it has the command in hand.
#[cfg(target_arch = "x86_64")]
fn retire_overdue_commands(now_ns: u64) -> u32 {
    let abar = AHCI_ABAR.load(Ordering::Acquire);
    if abar == 0 {
        return 0;
    }
    let implemented = AHCI_PORTS_IMPLEMENTED.load(Ordering::Relaxed);
    let mut retired = 0;
    for port in 0..MAX_PORTS {
        if implemented & (1 << port) == 0 {
            continue;
        }
        report_stalled_owner(port, now_ns);
        let cmd_num = PORT_ACTIVE_CMD_NUM[port].load(Ordering::Acquire);
        if cmd_num == 0 {
            continue;
        }
        let armed_at = PORT_ARMED_AT_NS[port].load(Ordering::Acquire);
        let due = armed_at
            .saturating_add(AHCI_TIMEOUT_SECS * 1_000_000_000)
            .saturating_add(OVERDUE_GRACE_NS);
        if now_ns < due {
            continue;
        }
        let Some(status_guard) = PORT_POLL[port].try_lock() else {
            continue;
        };
        // Issue publishes the token, its time and the active bit under this
        // lock, so the token read before it names this command only if it is
        // still the armed one.
        if PORT_ACTIVE_CMD_NUM[port].load(Ordering::Acquire) != cmd_num
            || PORT_ARMED_AT_NS[port].load(Ordering::Acquire) != armed_at
            || PORT_ACTIVE_MASK[port].load(Ordering::Acquire) & 1 == 0
        {
            continue;
        }
        let ci = port_read(abar, port, PORT_CI);
        let port_is = port_read(abar, port, PORT_IS);
        let tfd = port_read(abar, port, PORT_TFD);
        if slot0_can_retire(ci, port_is, tfd) {
            let regs = TimeoutRegisters {
                ci,
                port_is,
                tfd,
                hba_is: hba_read(abar, HBA_IS),
                acked_errors: PORT_ACKED_ERRORS[port].load(Ordering::Relaxed),
            };
            // As the interrupt handler retires it: keep the status for the
            // waiter's receipt, acknowledge it, then publish the token.
            save_command_errors(port, port_is, tfd);
            ack_port_interrupt(abar, port, port_is);
            PORT_ACTIVE_MASK[port].fetch_and(!1, Ordering::AcqRel);
            PORT_ACTIVE_CMD_NUM[port].store(0, Ordering::Release);
            AHCI_COMPLETIONS[port][0].complete(cmd_num);
            drop(status_guard);
            record_lost_notification(port, cmd_num, regs);
            retired += 1;
        } else {
            drop(status_guard);
            if PORT_OVERDUE_REPORTED[port].load(Ordering::Relaxed) != cmd_num
                && OVERDUE_NOTICES[port].post_again(format_args!(
                    "AHCI_COMMAND_OVERDUE port={port} token={cmd_num} age_ms={} CI={ci:#x} TFD={tfd:#x}",
                    now_ns.saturating_sub(armed_at) / 1_000_000,
                ))
            {
                PORT_OVERDUE_REPORTED[port].store(cmd_num, Ordering::Relaxed);
            }
        }
    }
    retired
}

/// Report, once per ownership, an owner that has held `port` for
/// `OWNER_STALL_NS`.
#[cfg(target_arch = "x86_64")]
fn report_stalled_owner(port: usize, now_ns: u64) {
    let owner = PORT_IO_OWNER[port].load(Ordering::Acquire);
    if owner == 0 {
        return;
    }
    // Written before the owner it belongs to, so it is at least as new.
    let since = PORT_OWNED_SINCE_NS[port].load(Ordering::Acquire);
    if since == 0 || now_ns < since.saturating_add(OWNER_STALL_NS) {
        return;
    }
    if PORT_STALL_REPORTED[port].load(Ordering::Relaxed) != since
        && STALL_NOTICES[port].post_again(format_args!(
            "AHCI_PORT_OWNER_STALLED port={port} owner={owner} age_ms={} token={}",
            now_ns.saturating_sub(since) / 1_000_000,
            PORT_ACTIVE_CMD_NUM[port].load(Ordering::Acquire),
        ))
    {
        PORT_STALL_REPORTED[port].store(since, Ordering::Relaxed);
    }
}

/// Start the overdue scan's kernel thread, once, after the controller is
/// published. It is not pinned, so a CPU held by another thread does not
/// hold it too.
#[cfg(target_arch = "x86_64")]
fn start_overdue_scan() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if crate::task::kthread::kthread_run(overdue_scan, "ahci-overdue").is_err() {
        crate::serial_println!("[ahci] overdue command scan could not start");
    }
}

#[cfg(target_arch = "x86_64")]
fn overdue_scan() {
    use crate::task::{scheduler, thread::ThreadState};
    let Some(tid) = scheduler::current_thread_id() else { return };
    loop {
        let wake_at = monotonic_ns().saturating_add(1_000_000_000);
        scheduler::with_current(|scheduler| scheduler.block_current_for_timer(wake_at));
        scheduler::yield_current();
        while scheduler::thread_state(tid) == Some(ThreadState::BlockedOnTimer) {
            crate::arch_halt_while_blocked();
        }
        retire_overdue_commands(monotonic_ns());
    }
}

/// The block I/O caller rule (design §6) for a command the driver issues
/// itself, outside `begin_port_io`: attach-time IDENTIFY and IDENTIFY after a
/// port reset. ARM64 attaches in early boot and polls; x86 attaches on its
/// boot_storage kernel thread, after the first dispatch, and sleeps on the
/// completion interrupt armed before IDENTIFY. A recovery runs in the
/// admitted caller's context or on a worker that may park.
fn own_command_io() -> Result<IoContext, &'static str> {
    let io = crate::task::park::io_context().map_err(|_| "AHCI: command from a context that may not sleep")?;
    if io == IoContext::Sleepable && !completion_ready_here() {
        return Err("AHCI: no completion source on this CPU");
    }
    Ok(io)
}

/// Whether a sleeping caller's command on this CPU has a completion source
/// (design §6; DEV-48(3)): the controller's interrupt, or this CPU's
/// completion poller. A CPU without one is not ready: its requests are
/// refused, never polled.
fn completion_ready_here() -> bool {
    AHCI_IRQ.load(Ordering::Relaxed) != 0 || poller_on_this_cpu()
}

/// Wait for a slot-0 command to complete, with NO locks held.
///
/// This is the second half of the split command issue protocol:
///   1. Lock → `setup_cmd_slot0()` → unlock    (issues PORT_CI)
///   2. `wait_cmd_slot0()` with no lock held     (sleeps / polls)
///   3. [Optional] Lock → finish (cache invalidate, copy result)
///
/// The token's `WaitBy` selects the wait:
///
/// SLEEP (`Interrupt` or `Poller`): `Completion::wait_timeout()` puts the
///   thread into `BlockedOnIO` state while the scheduler runs other threads.
///   The ISR, or this CPU's completion poller, calls `complete()` →
///   `unblock_for_io()` to wake us.
///
/// EARLY BOOT (`EarlyBootPoll`): the boot thread, holding the early-boot
///   I/O token, polls PxCI and PxIS (AHCI 1.3.1) against a deadline and arms
///   no scheduler wake.
fn wait_cmd_slot0(token: CmdToken) -> Result<(), &'static str> {
    let abar = AHCI_ABAR.load(Ordering::Relaxed);
    let port = token.port;
    if let Err(error) = wait_cmd_slot0_inner(&token) {
        recover_failed_command(abar, port, true);
        return Err(error);
    }
    let receipt = command_receipt(abar, port);
    if let Err(error) = receipt.validate() {
        recover_failed_command(abar, port, receipt.ci & 1 != 0 && receipt.port_is & PORT_IRQ_ERROR == 0);
        return Err(error);
    }
    if read_prdbc(token.dma_index)? != token.expected_bytes {
        // The HBA has cleared PxCI. Reject the transfer before copy-out.
        return Err("AHCI: unexpected transfer byte count");
    }

    #[cfg(target_arch = "x86_64")]
    PORT_IO_COMPLETED[port].fetch_add(1, Ordering::Relaxed);
    Ok(())
}

#[cfg(target_arch = "x86_64")]
static PORT_IO_COMPLETED: [AtomicU64; MAX_PORTS] = [const { AtomicU64::new(0) }; MAX_PORTS];

#[cfg(target_arch = "x86_64")]
pub(crate) fn completed_io(port: usize) -> u64 {
    PORT_IO_COMPLETED[port].load(Ordering::Relaxed)
}

/// Diagnostic-only snapshot. The feeder can be stuck waiting for the port,
/// so the observer must not take either the port or controller mutex.
#[cfg(target_arch = "x86_64")]
pub(crate) fn report_watchdog_port(port: usize) {
    let abar = AHCI_ABAR.load(Ordering::Acquire);
    if abar == 0 || port >= MAX_PORTS {
        return;
    }
    crate::serial_println!(
        "[watchdog] AHCI port={} owner={} completed={} command={} ci={:#x} tfd={:#x}",
        port, PORT_IO_OWNER[port].load(Ordering::Acquire), completed_io(port),
        PORT_ACTIVE_CMD_NUM[port].load(Ordering::Acquire),
        port_read(abar, port, PORT_CI), port_read(abar, port, PORT_TFD),
    );
}

fn wait_cmd_slot0_inner(token: &CmdToken) -> Result<(), &'static str> {
    let abar = AHCI_ABAR.load(Ordering::Relaxed);
    let port = token.port;
    let cmd_num = token.cmd_num;

    if token.wait_by != WaitBy::EarlyBootPoll {
        // ============================================================
        // SCHEDULER SLEEP PATH (normal operation, timer running)
        //
        // No lock is held here.  Completion::wait_timeout() atomically
        // checks done and calls block_current_for_io() under the scheduler
        // lock, preventing a race with complete() from the ISR.
        // ============================================================
        const TIMEOUT_NS: u64 = 5_000_000_000; // 5 s — Linux default
        if token.wait_by == WaitBy::Poller {
            kick_poller();
        }
        let wait_result =
            AHCI_COMPLETIONS[port][0].wait_timeout_uninterruptible_observed(cmd_num, TIMEOUT_NS, |stage| trace_wait_event(port, cmd_num, stage));
        match wait_result {
            Ok(true) => return Ok(()),
            Ok(false) => return resolve_wait_timeout(abar, port, cmd_num),
            Err(_) => return Err("AHCI: command wait failed"),
        }
    } else {
        // Only early boot polls since E2.4, so a poll with the interrupt
        // registered is always before the scheduler dispatches.
        if token.has_irq {
            AHCI_POLLED_POST_REGISTRATION_COUNT.fetch_add(1, Ordering::Relaxed);
            AHCI_POLLED_POST_REG_PRE_SCHEDULER.fetch_add(1, Ordering::Relaxed);
        }
        AHCI_POLLED_COMPLETION_COUNT.fetch_add(1, Ordering::Relaxed);
        let (start, freq) = read_cntpct_and_freq();
        let deadline = start + freq * AHCI_TIMEOUT_SECS;
        // P12-Site-2: bounded early-boot polling, with the early-boot I/O
        // token held. Take the status lock only to retire the slot and
        // acknowledge the sampled event.
        loop {
            let ci = port_read(abar, port, PORT_CI);
            let is = port_read(abar, port, PORT_IS);
            if ci & 1 == 0 || is & PORT_IRQ_ERROR != 0
                || PORT_ACTIVE_MASK[port].load(Ordering::Acquire) & 1 == 0
            {
                let _status_guard = PORT_POLL[port].lock();
                let tfd = port_read(abar, port, PORT_TFD);
                save_command_errors(port, is, tfd);
                ack_port_interrupt(abar, port, is);
                PORT_ACTIVE_MASK[port].store(0, Ordering::Release);
                return Ok(());
            }

            if read_cntpct() >= deadline {
                return resolve_wait_timeout(abar, port, cmd_num);
            }

            #[cfg(target_arch = "aarch64")]
            unsafe {
                core::arch::asm!("yield", options(nomem, nostack));
            }
            #[cfg(not(target_arch = "aarch64"))]
            core::hint::spin_loop();
        }
    }
}

// =============================================================================
// Completion pollers (no completion interrupt)
// =============================================================================

/// Each CPU's completion poller, once it runs; 0 before. On a controller whose
/// completions raise no interrupt this kernel can take (VMware's ARM64 platform
/// has no GICv2m), a command used to be busy-polled by the thread that issued
/// it, inside its system call, so that thread did not sleep in the command's
/// completion wait and the block EINTR oracle could not land a signal on a
/// parked reader (#2139). The waiter now hands its command to its own CPU's
/// poller and parks in that wait, as it would for the interrupt; the CPU runs
/// the poller next, which reads the ports while a command is active and
/// completes it as the interrupt handler does, then yields to the waiter.
const POLLER_CPUS: usize = 8;
static POLLER_TID: [AtomicU64; POLLER_CPUS] = [const { AtomicU64::new(0) }; POLLER_CPUS];
/// A poller is blocked with no command armed (IDLE) or looking (RUNNING).
/// Waiters move IDLE to RUNNING and wake it; only the poller moves it back.
static POLLER_STATE: [AtomicU8; POLLER_CPUS] = [const { AtomicU8::new(POLLER_IDLE) }; POLLER_CPUS];
#[cfg(target_arch = "aarch64")]
static POLLER_SPAWNED: [AtomicBool; POLLER_CPUS] = [const { AtomicBool::new(false) }; POLLER_CPUS];
const POLLER_IDLE: u8 = 0;
const POLLER_RUNNING: u8 = 1;
/// Spin hints between a poller's looks at the ports.
#[cfg(target_arch = "aarch64")]
const POLLER_PAUSE: u32 = 32;

fn this_cpu() -> usize {
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        POLLER_CPUS
    }
}

fn poller_on_this_cpu() -> bool {
    POLLER_TID.get(this_cpu()).is_some_and(|tid| tid.load(Ordering::Acquire) != 0)
}

/// Hand an armed command to this CPU's poller. The caller runs with preemption
/// disabled until it parks, so the poller is the CPU's next thread.
fn kick_poller() {
    let cpu = this_cpu();
    let (Some(tid), Some(state)) = (POLLER_TID.get(cpu), POLLER_STATE.get(cpu)) else { return };
    let tid = tid.load(Ordering::Acquire);
    if tid != 0 && state.swap(POLLER_RUNNING, Ordering::AcqRel) == POLLER_IDLE {
        crate::task::scheduler::wake_thread_any_context(tid);
    }
}

/// Complete each port's active slot-0 command that has finished, as the interrupt
/// handler does. Returns whether a command is still active.
#[cfg(target_arch = "aarch64")]
fn poll_ports() -> bool {
    let abar = AHCI_ABAR.load(Ordering::Relaxed);
    let implemented = AHCI_PORTS_IMPLEMENTED.load(Ordering::Relaxed);
    let mut active_left = false;
    let mut completed_any = false;
    for port in 0..MAX_PORTS {
        if implemented & (1 << port) == 0 {
            continue;
        }
        let Some(poll_guard) = PORT_POLL[port].try_lock() else {
            active_left = true;
            continue;
        };
        let active = PORT_ACTIVE_MASK[port].load(Ordering::Acquire) & AHCI_TRACKED_SLOT_MASK;
        if active & 1 == 0 {
            continue;
        }
        let ci = port_read(abar, port, PORT_CI);
        let is = port_read(abar, port, PORT_IS);
        let tfd = port_read(abar, port, PORT_TFD);
        if !slot0_can_retire(ci, is, tfd) {
            active_left = true;
            continue;
        }
        save_command_errors(port, is, tfd);
        ack_port_interrupt(abar, port, is);
        if PORT_ACTIVE_MASK[port].fetch_and(!1, Ordering::AcqRel) & 1 != 0 {
            let cmd_num = PORT_ACTIVE_CMD_NUM[port].swap(0, Ordering::AcqRel);
            if cmd_num != 0 {
                trace_retirement(port, cmd_num, 0, active, ci, is, false);
                AHCI_COMPLETIONS[port][0].complete(cmd_num);
                trace_command_event(port, cmd_num, 0, EventKind::ReceiptRecorded, ci, is, tfd, 0);
                completed_any = true;
            }
        }
        drop(poll_guard);
    }
    // The completion buffered the waiter's wake: a scheduling pass applies it,
    // and the waiter runs ahead of this poller.
    if completed_any {
        crate::task::scheduler::yield_current();
    }
    active_left
}

/// Block the poller until a waiter hands it a command (RUNNING), as an I/O wait,
/// the one blocked state a wake from interrupt context applies to.
#[cfg(target_arch = "aarch64")]
fn poller_wait(tid: u64, state: &AtomicU8) {
    while state.load(Ordering::Acquire) != POLLER_RUNNING {
        crate::task::scheduler::with_scheduler(|sched| {
            sched.block_current_for_io_with_timeout(None);
            if state.load(Ordering::Acquire) == POLLER_RUNNING {
                sched.unblock(tid);
            }
        });
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
    }
}

#[cfg(target_arch = "aarch64")]
fn completion_poller(cpu: usize) {
    let Some(tid) = crate::task::scheduler::current_thread_id() else { return };
    let (Some(slot), Some(state)) = (POLLER_TID.get(cpu), POLLER_STATE.get(cpu)) else { return };
    slot.store(tid, Ordering::Release);
    loop {
        poller_wait(tid, state);
        // ALLOWLIST: P12-Site-9 completion poller; bounded by each waiter's 5 s timeout,
        // which disarms its command. See docs/polling-allowlist.md.
        while poll_ports() {
            for _ in 0..POLLER_PAUSE {
                core::hint::spin_loop();
            }
        }
        state.store(POLLER_IDLE, Ordering::Release);
        // A command armed after the last look found the state RUNNING and did not wake us.
        let implemented = AHCI_PORTS_IMPLEMENTED.load(Ordering::Relaxed);
        let armed = (0..MAX_PORTS).any(|port| {
            implemented & (1 << port) != 0 && PORT_ACTIVE_MASK[port].load(Ordering::Acquire) & 1 != 0
        });
        if armed {
            state.store(POLLER_RUNNING, Ordering::Release);
        }
    }
}

/// Start `cpu`'s completion poller, when the controller's completions raise
/// no interrupt this kernel takes (DEV-48(3)): each CPU's poller starts as
/// that CPU comes online, before it dispatches. CPU 0's starts at the first
/// dispatch, before the early-boot token is revoked, and arms the
/// controller's completion source for the readiness check there; each
/// secondary's starts in its bring-up, before it unmasks interrupts. A
/// secondary that arrives ahead of a lower-numbered one is not yet counted
/// online, and the scheduler treats it as offline (`cpu_accepts_wakeups`,
/// `spawn_on_cpu`) until it is; the arrival whose count
/// covers it starts its poller (`admission::pollers_to_start`). A CPU without
/// a poller is not ready: its sleeping requests are refused.
#[cfg(target_arch = "aarch64")]
pub fn start_completion_poller(cpu: usize) {
    use crate::arch_impl::aarch64::smp;
    if AHCI_ABAR.load(Ordering::Relaxed) == 0 || AHCI_IRQ.load(Ordering::Relaxed) != 0 || cpu >= POLLER_CPUS {
        return;
    }
    let counted = smp::cpus_online() as usize;
    let (mut online, mut spawned) = (0u64, 0u64);
    for other in 0..POLLER_CPUS {
        online |= u64::from(smp::is_cpu_online(other)) << other;
        spawned |= u64::from(POLLER_SPAWNED[other].load(Ordering::Acquire)) << other;
    }
    let start = admission::pollers_to_start(cpu, counted, online, spawned);
    if start & (1 << cpu) == 0 && spawned & (1 << cpu) == 0 {
        // A CPU counted online out of order cannot take a CPU-affine thread
        // yet. The arrival whose count covers it starts its poller.
        crate::serial_println!("[ahci] no completion poller on CPU {} yet: not counted online", cpu);
    }
    for other in (0..POLLER_CPUS).filter(|other| start & (1 << other) != 0) {
        spawn_completion_poller(other);
    }
}

#[cfg(target_arch = "aarch64")]
fn spawn_completion_poller(cpu: usize) {
    if POLLER_SPAWNED[cpu].swap(true, Ordering::AcqRel) {
        return;
    }
    // One digit covers each CPU with a slot in the poller arrays.
    const _: () = assert!(POLLER_CPUS <= 10);
    let mut name = *b"kahci_poll/0";
    name[11] += cpu as u8;
    let name = core::str::from_utf8(&name).expect("ASCII AHCI poller name");
    match crate::task::kthread::kthread_run_on_cpu(move || completion_poller(cpu), name, cpu) {
        Ok(handle) => {
            // Published at the spawn, so the CPU is ready before the poller
            // first runs: a waiter's kick finds it, and its first look finds
            // the command armed.
            POLLER_TID[cpu].store(handle.tid(), Ordering::Release);
            if cpu == 0 {
                crate::task::park::arm_completion_source(crate::task::park::BlockSource::Ahci, 0);
            }
        }
        Err(error) => crate::serial_println!("[ahci] no completion poller on CPU {}: {:?}", cpu, error),
    }
}

// =============================================================================
// Controller Implementation
// =============================================================================

impl AhciController {
    /// Create and initialize an AHCI controller from a PCI device.
    fn init(pci_dev: &pci::Device) -> Result<Self, &'static str> {
        // AHCI uses BAR5 (ABAR)
        let bar5 = &pci_dev.bars[5];
        if !bar5.is_valid() || bar5.is_io {
            return Err("AHCI: BAR5 not valid or not MMIO");
        }

        #[cfg(target_arch = "aarch64")]
        let abar_virt = HHDM_BASE + bar5.address;
        #[cfg(target_arch = "x86_64")]
        let abar_virt = {
            if bar5.address == 0 || bar5.size < 0x300 {
                return Err("AHCI: invalid register aperture");
            }
            if crate::time::tsc::frequency_hz() == 0 {
                return Err("AHCI: clock not calibrated");
            }
            // Completions arrive by MSI wherever the local APIC takes them, which
            // needs no knowledge of the platform's INTx wiring. Otherwise the
            // driver completes on the INTx line the config space names, which is
            // the line it drives only where that wiring is known.
            if !uses_msi(pci_dev) {
                if !crate::arch_impl::x86_64::irq::pci_intx_routing_known() {
                    return Err("AHCI: no MSI, and PCI INTx routing unknown on this firmware");
                }
                if !matches!(pci_dev.interrupt_line, 10 | 11) {
                    return Err("AHCI: unsupported PCI interrupt line");
                }
            }
            let offset = (bar5.address & 0xfff) as usize;
            crate::memory::map_mmio(bar5.address & !0xfff, bar5.size as usize + offset)? as u64
                + offset as u64
        };

        // Enable PCI bus mastering and memory space
        pci_dev.enable_bus_master();
        pci_dev.enable_memory_space();

        #[cfg(target_arch = "x86_64")]
        {
            pci_dev.disable_intx();
            let pi = hba_read(abar_virt, HBA_PI);
            let required = 0x100 + (32 - pi.leading_zeros()) as u64 * PORT_REG_SIZE as u64;
            if required > bar5.size {
                return Err("AHCI: implemented ports exceed BAR5");
            }
            // AHCI 1.3.1 section 10.6: claim OS ownership before resetting firmware state.
            if hba_read(abar_virt, 0x24) & 1 != 0 {
                let bohc = hba_read(abar_virt, 0x28);
                hba_write(abar_virt, 0x28, bohc | (1 << 1));
                let (start, freq) = read_cntpct_and_freq();
                while hba_read(abar_virt, 0x28) & ((1 << 0) | (1 << 4)) != 0 {
                    if read_cntpct().wrapping_sub(start) >= freq * AHCI_TIMEOUT_SECS {
                        return Err("AHCI: BIOS ownership handoff timed out");
                    }
                    core::hint::spin_loop();
                }
            }
            hba_write(abar_virt, HBA_GHC, GHC_AE);
            hba_write(abar_virt, HBA_GHC, GHC_AE | GHC_HR);
            let (start, freq) = read_cntpct_and_freq();
            while hba_read(abar_virt, HBA_GHC) & GHC_HR != 0 {
                if read_cntpct().wrapping_sub(start) >= freq {
                    return Err("AHCI: HBA reset timed out");
                }
                core::hint::spin_loop();
            }
        }
        // x86 attaches on the boot_storage kernel thread, after the first
        // dispatch, where IDENTIFY sleeps on its completion (design §6). So
        // the completion interrupt is armed before init_common issues it.
        #[cfg(target_arch = "x86_64")]
        {
            if uses_msi(pci_dev) {
                // A failure leaves AHCI_IRQ at 0: the controller then has no
                // completion source, and its sleeping commands are refused.
                match crate::arch_impl::x86_64::msi::enable(pci_dev, timeout_msi::interrupt_entry) {
                    Ok(vector) => {
                        AHCI_IRQ_EDGE.store(true, Ordering::Relaxed);
                        AHCI_IRQ.store(u32::from(vector), Ordering::Release);
                        log::info!(
                            "[ahci] attached by MSI: {:02x}:{:02x}.{} vector {:#x}",
                            pci_dev.bus,
                            pci_dev.device,
                            pci_dev.function,
                            vector
                        );
                    }
                    Err(e) => log::warn!("[ahci] MSI not enabled, no completion source: {}", e),
                }
            } else {
                AHCI_IRQ_EDGE.store(false, Ordering::Relaxed);
                AHCI_IRQ.store(pci_dev.interrupt_line as u32, Ordering::Release);
                pci_dev.enable_intx();
            }
        }

        let controller = match Self::init_common(abar_virt) {
            Ok(controller) => controller,
            Err(error) => {
                // No controller completes through the interrupt armed above.
                #[cfg(target_arch = "x86_64")]
                AHCI_IRQ.store(0, Ordering::Release);
                return Err(error);
            }
        };

        // Set up MSI/MSI-X interrupt after the controller is running.
        #[cfg(target_arch = "aarch64")]
        setup_ahci_msi(pci_dev);

        Ok(controller)
    }

    /// Create and initialize an AHCI controller from a known MMIO base address.
    ///
    /// Used for platform devices (e.g., Parallels Desktop) where the AHCI
    /// controller is not on the PCI bus but at a fixed MMIO address.
    /// After port initialization, probes for the wired GIC SPI so subsequent
    /// I/O uses interrupt-driven completion instead of MMIO polling.
    #[cfg(target_arch = "aarch64")]
    fn init_from_mmio(abar_phys: u64) -> Result<Self, &'static str> {
        let abar_virt = HHDM_BASE + abar_phys;

        crate::serial_println!(
            "[ahci] Platform AHCI at phys {:#x}, virt {:#x}",
            abar_phys,
            abar_virt
        );

        let controller = Self::init_common(abar_virt)?;

        // Probe for the wired SPI. Issues a fresh IDENTIFY command and
        // checks GICD_ISPENDR while PORT_IS is still set (interrupt asserted).
        #[cfg(target_arch = "aarch64")]
        probe_platform_irq(&controller);

        Ok(controller)
    }

    /// Common AHCI controller initialization.
    ///
    /// Enables AHCI mode, reads capabilities, discovers ports, and
    /// issues IDENTIFY DEVICE to each connected SATA drive.
    fn init_common(abar_virt: u64) -> Result<Self, &'static str> {
        // Store ABAR for the interrupt handler (must happen before any port init
        // that might issue commands).
        AHCI_ABAR.store(abar_virt, Ordering::Release);

        // Enable AHCI mode and global interrupt enable.
        // GHC_IE (bit 1) allows the HBA to generate MSI/INTx completions.
        let ghc = hba_read(abar_virt, HBA_GHC);
        #[cfg(target_arch = "aarch64")]
        hba_write(abar_virt, HBA_GHC, ghc | GHC_AE | GHC_IE);
        // x86 arms its completion interrupt before this (AhciController::init),
        // so IDENTIFY's completion can raise it.
        #[cfg(target_arch = "x86_64")]
        hba_write(
            abar_virt,
            HBA_GHC,
            (ghc | GHC_AE) & !GHC_IE | if AHCI_IRQ.load(Ordering::Acquire) != 0 { GHC_IE } else { 0 },
        );

        // Read capabilities
        let cap = hba_read(abar_virt, HBA_CAP);
        let num_cmd_slots = ((cap >> 8) & 0x1F) + 1;
        let num_ports = (cap & 0x1F) + 1;
        let ports_implemented = hba_read(abar_virt, HBA_PI);
        AHCI_PORTS_IMPLEMENTED.store(ports_implemented, Ordering::Release);
        let version = hba_read(abar_virt, HBA_VS);

        // VS holds the major version in bits 31:16 and the minor version's two
        // digits in bits 15:8 and 7:0 (0x0001_0301 is 1.3.1).
        crate::serial_println!(
            "[ahci] HBA version {:x}.{:x}.{:x}, {} ports, {} cmd slots, PI={:#010x}",
            version >> 16,
            (version >> 8) & 0xFF,
            version & 0xFF,
            num_ports,
            num_cmd_slots,
            ports_implemented,
        );

        // Initialize DMA memory references
        #[cfg(target_arch = "aarch64")]
        {
            let dma_storage_ptr = &raw mut DMA_STORAGE;
            let mut dma_lock = PORT_DMA.lock();
            for i in 0..MAX_DMA_PORTS {
                dma_lock[i] = Some(unsafe { &mut (*dma_storage_ptr).ports[i] });
            }
            drop(dma_lock);
        }

        let mut controller = AhciController {
            abar_virt,
            num_cmd_slots,
            ports_implemented,
            ports: core::array::from_fn(|_| None),
        };

        #[cfg(target_arch = "x86_64")]
        spin_up_ports(abar_virt, cap, ports_implemented);

        // Discover and initialize ports
        let mut dma_index = 0;
        for port_num in 0..MAX_PORTS {
            if (ports_implemented & (1 << port_num)) == 0 {
                continue;
            }
            #[cfg(target_arch = "x86_64")]
            {
                // Quiesce even empty and unsupported ports before exposing RAM to DMA.
                controller.stop_cmd(port_num);
                port_write(abar_virt, port_num, PORT_IE, 0);
                if port_read(abar_virt, port_num, PORT_CMD) & (PORT_CMD_CR | PORT_CMD_FR) != 0 {
                    return Err("AHCI: firmware port engine did not stop");
                }
            }
            if dma_index >= MAX_DMA_PORTS {
                crate::serial_println!(
                    "[ahci] Warning: more ports than DMA slots, skipping port {}",
                    port_num
                );
                continue;
            }

            if let Some(port) = controller.init_port(port_num, dma_index) {
                if let Some(disk) = port.geometry {
                    crate::serial_println!(
                        "[ahci] Port {}: {} logical sectors of {} bytes, physical {} bytes, alignment {:?}",
                        port_num, disk.sectors, disk.logical_bytes, disk.physical_bytes, disk.alignment_offset,
                    );
                }
                controller.ports[port_num] = Some(port);
                dma_index += 1;
            }
        }

        Ok(controller)
    }

    /// Initialize a single port. Returns None if no device is present.
    fn init_port(&self, port_num: usize, dma_index: usize) -> Option<AhciPort> {
        let abar = self.abar_virt;

        // Check SATA Status for device presence
        let ssts = port_read(abar, port_num, PORT_SSTS);
        if (ssts & SSTS_DET_MASK) != SSTS_DET_PRESENT {
            return None;
        }

        for completion in &AHCI_COMPLETIONS[port_num] {
            completion.reset();
        }

        #[cfg(target_arch = "x86_64")]
        {
            // Allocate RAM through the direct map rather than translating the PIE
            // kernel's static .dma section. allocate_contiguous_frames supplies the run.
            // dma::alloc gives the run zeroed, below 4 GiB unless CAP.S64A
            // is set (AHCI 1.3.1, 3.1.1), with its CPU and bus addresses.
            use crate::memory::dma;
            let bytes = core::mem::size_of::<PortDmaMem>() as u64;
            let mut buffer = None;
            let placed = port_dma::place(
                hba_read(abar, HBA_CAP),
                bytes,
                |frames, below_4g| {
                    let limit = if below_4g { dma::Limit::Dma32 } else { dma::Limit::Any };
                    let run = dma::alloc(frames * 4096, limit)?;
                    let phys = run.bus();
                    buffer = Some(run);
                    Some(phys)
                },
                |phys, _| {
                    crate::serial_println!(
                        "[ahci] Port {}: DMA at {:#x} exceeds controller's 32-bit address limit",
                        port_num,
                        phys
                    );
                },
            );
            let Some(buffer) = buffer else { return None };
            if placed.is_none() {
                buffer.free();
                return None;
            }
            let (virt, _) = buffer.leak();
            let virt = virt as u64;
            PORT_DMA.lock()[dma_index] = Some(unsafe { &mut *(virt as *mut PortDmaMem) });
        }

        // Stop command engine before reconfiguring
        self.stop_cmd(port_num);

        // Compute DMA physical address from the PORT_DMA reference (not &raw const DMA_STORAGE).
        // The PORT_DMA reference was set up once during init_common. Translate
        // that reference for the HBA descriptor, including when it uses
        // VMware's linked alias of the relocated DMA storage.
        let dma_lock = PORT_DMA.lock();
        let dma_phys = if let Some(dma_mem) = &dma_lock[dma_index] {
            let ptr = *dma_mem as *const PortDmaMem as *mut u8;
            let size = core::mem::size_of::<PortDmaMem>();
            unsafe {
                core::ptr::write_bytes(ptr, 0, size);
            }
            dma_cache_clean(ptr as *const u8, size);
            crate::memory::dma::bus_of(ptr as u64)
        } else {
            drop(dma_lock);
            return None;
        };
        drop(dma_lock);

        // Command List Base
        let clb_phys = dma_phys;
        port_write(abar, port_num, PORT_CLB, clb_phys as u32);
        port_write(abar, port_num, PORT_CLBU, (clb_phys >> 32) as u32);

        // FIS Base
        let fb_phys = dma_phys + core::mem::offset_of!(PortDmaMem, received_fis) as u64;
        port_write(abar, port_num, PORT_FB, fb_phys as u32);
        port_write(abar, port_num, PORT_FBU, (fb_phys >> 32) as u32);

        // Clear interrupt status and error
        port_write(abar, port_num, PORT_IS, 0xFFFF_FFFF);
        port_write(abar, port_num, PORT_SERR, 0xFFFF_FFFF);

        port_write(abar, port_num, PORT_IE, PORT_IRQ_ENABLE);

        // Start command engine
        self.start_cmd(port_num);

        // A freshly linked device reports its signature in its first D2H
        // Register FIS, which clears PxTFD.STS.BSY (AHCI 1.3.1, 10.1.2).
        #[cfg(target_arch = "x86_64")]
        if self.wait_ready(port_num).is_err() {
            crate::serial_println!("[ahci] Port {}: no signature from the device", port_num);
        }

        // Determine device type from signature
        let sig = port_read(abar, port_num, PORT_SIG);
        let device_type = match sig {
            SIG_SATA => DeviceType::Sata,
            SIG_ATAPI => DeviceType::Atapi,
            _ => DeviceType::Unknown,
        };

        // For SATA devices, issue IDENTIFY DEVICE for capacity and cache state.
        let geometry = if device_type == DeviceType::Sata {
            match self.identify_device(port_num, dma_index) {
                Ok((geometry, supported, enabled)) => {
                    crate::serial_println!(
                        "[ahci] Port {}: volatile write cache supported={} enabled={}",
                        port_num,
                        supported,
                        enabled,
                    );
                    Some(geometry)
                }
                Err(error) => {
                    crate::serial_println!("[ahci] Port {} not attached: {}", port_num, error);
                    None
                }
            }
        } else {
            None
        };

        Some(AhciPort {
            port_num,
            geometry,
            dma_index,
        })
    }

    /// Stop the command engine for a port.
    fn stop_cmd(&self, port: usize) {
        let abar = self.abar_virt;
        let mut cmd = port_read(abar, port, PORT_CMD);

        // Clear ST (Start)
        cmd &= !PORT_CMD_ST;
        port_write(abar, port, PORT_CMD, cmd);

        // P12 allowlist: bounded AHCI engine register handshake.
        // Linux: ahci_stop_engine() uses ata_wait_register() in libahci.c.
        // Cap: 1,000,000 iterations; applies to CR/FR engine waits here.
        // Wait for CR (Command List Running) to clear
        for _ in 0..1_000_000 {
            if (port_read(abar, port, PORT_CMD) & PORT_CMD_CR) == 0 {
                break;
            }
            core::hint::spin_loop();
        }

        // Clear FRE (FIS Receive Enable)
        cmd = port_read(abar, port, PORT_CMD);
        cmd &= !PORT_CMD_FRE;
        port_write(abar, port, PORT_CMD, cmd);

        // Wait for FR (FIS Receive Running) to clear
        for _ in 0..1_000_000 {
            if (port_read(abar, port, PORT_CMD) & PORT_CMD_FR) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    /// Start the command engine for a port.
    fn start_cmd(&self, port: usize) {
        let abar = self.abar_virt;

        // Wait for CR to clear
        for _ in 0..1_000_000 {
            if (port_read(abar, port, PORT_CMD) & PORT_CMD_CR) == 0 {
                break;
            }
            core::hint::spin_loop();
        }

        // Enable FRE, then ST
        let mut cmd = port_read(abar, port, PORT_CMD);
        cmd |= PORT_CMD_FRE;
        port_write(abar, port, PORT_CMD, cmd);

        cmd |= PORT_CMD_ST;
        port_write(abar, port, PORT_CMD, cmd);
    }

    /// Wait for port to be not busy.
    fn wait_ready(&self, port: usize) -> Result<(), &'static str> {
        let abar = self.abar_virt;
        // P12 allowlist: bounded ATA taskfile readiness handshake.
        // Linux: ata_wait_after_reset()/ata_wait_ready() in libata-core.c.
        // Cap: 1,000,000 iterations before reporting port busy timeout.
        for _ in 0..1_000_000 {
            let tfd = port_read(abar, port, PORT_TFD);
            if (tfd & (PORT_TFD_BSY | PORT_TFD_DRQ)) == 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err("AHCI: port busy timeout")
    }

    /// Prepare slot 0 and write PORT_CI = 1; return a token for the caller
    /// to pass to `wait_cmd_slot0` after releasing any locks.
    ///
    /// Does NOT wait.  The caller must call `wait_cmd_slot0(token)`
    /// with NO LOCKS HELD to block until the command completes or times out.
    ///
    /// # Preconditions
    /// DMA structures must be fully set up and cache-cleaned before calling.
    fn setup_cmd_slot0(
        &self, port: usize, dma_index: usize, expected_bytes: u32, io: IoContext,
    ) -> Result<CmdToken, &'static str> {
        let abar = self.abar_virt;
        if port_read(abar, port, PORT_CMD) & PORT_CMD_ST == 0 {
            return Err("AHCI: command engine not running");
        }

        // --- Determine wait mode BEFORE arming completions ---
        let has_irq = AHCI_IRQ.load(Ordering::Relaxed) != 0 && port < MAX_PORTS;
        let wait_by = match io {
            IoContext::EarlyBoot => WaitBy::EarlyBootPoll,
            IoContext::Sleepable if has_irq => WaitBy::Interrupt,
            IoContext::Sleepable if port < MAX_PORTS && poller_on_this_cpu() => WaitBy::Poller,
            IoContext::Sleepable => return Err("AHCI: no completion source on this CPU"),
        };
        let scheduler_running = wait_by != WaitBy::EarlyBootPoll;

        // Suppress device interrupts until the status lock is released. A
        // completion during publication is latched in PxIS and raises the
        // IRQ when PxIE is restored (AHCI 1.3.1, section 10.7.2).
        if has_irq {
            port_write(abar, port, PORT_IE, 0);
        }
        let status_guard = PORT_POLL[port].lock();
        let stale_is = port_read(abar, port, PORT_IS);
        ack_port_interrupt(abar, port, stale_is);
        AHCI_COMPLETIONS[port][0].reset();
        PORT_ACKED_ERRORS[port].store(0, Ordering::Relaxed);
        PORT_ACKED_TFD[port].store(0, Ordering::Relaxed);
        let cmd_num = next_cmd_num();
        PORT_ACTIVE_CMD_NUM[port].store(0, Ordering::Relaxed);
        if scheduler_running {
            AHCI_LAST_ARMED_PORT.store(port as u32, Ordering::Relaxed);
            AHCI_LAST_ARMED_CMD.store(cmd_num, Ordering::Relaxed);
            // The overdue scan's clock for this command, before its token.
            let (secs, nanos) = crate::time::get_monotonic_time_ns();
            PORT_ARMED_AT_NS[port].store(secs * 1_000_000_000 + nanos, Ordering::Release);
            PORT_ACTIVE_CMD_NUM[port].store(cmd_num, Ordering::Release);
        }
        // Track early polling too, so an ISR that acknowledges PxIS can
        // still save errors. Schedule wakes only for armed command tokens.
        PORT_ACTIVE_MASK[port].store(1, Ordering::Release);

        trace_command_event(port, cmd_num, 0, EventKind::Issue,
            port_read(abar, port, PORT_CI), port_read(abar, port, PORT_IS),
            port_read(abar, port, PORT_TFD), 0);
        // Write PORT_CI to issue the command.
        port_write(abar, port, PORT_CI, 1);

        // DSB SY + ISB: ensure the PORT_CI MMIO write is fully committed to
        // the device interconnect before we enter the wait loop. On ARM64,
        // device memory writes can be buffered in the store buffer; without
        // this barrier the HBA may not see the command issue for many cycles,
        // causing the completion interrupt to arrive late (or appear to not
        // arrive at all if we time out first).
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("dsb sy", options(nostack, preserves_flags));
            core::arch::asm!("isb", options(nostack, preserves_flags));
        }

        trace_command_event(port, cmd_num, 0, EventKind::Issued,
            port_read(abar, port, PORT_CI), port_read(abar, port, PORT_IS),
            port_read(abar, port, PORT_TFD), 0);
        drop(status_guard);
        if has_irq {
            port_write(abar, port, PORT_IE, PORT_IRQ_ENABLE);
        }
        Ok(CmdToken {
            port,
            cmd_num,
            dma_index,
            expected_bytes,
            has_irq,
            wait_by,
        })
    }

    /// Dump full diagnostic state on command timeout.
    ///
    /// Extracted from issue_cmd_slot0 to keep the hot path clean.
    fn dump_timeout_state(&self, port: usize, cmd_num: u32) {
        // Delegate to the free function — abar is identical to self.abar_virt.
        dump_timeout_state_free(port, cmd_num, None);
    }
}

/// Dump full diagnostic state on command timeout.
///
/// Free function variant used by `wait_cmd_slot0` (which has no `self`).
/// Reads ABAR from the `AHCI_ABAR` static set during controller init.
fn dump_timeout_state_free(port: usize, cmd_num: u32, regs: Option<TimeoutRegisters>) {
    let abar = AHCI_ABAR.load(Ordering::Relaxed);
    let TimeoutRegisters { ci, port_is: is, tfd, hba_is: hba_is_timeout, acked_errors } =
        regs.unwrap_or_else(|| TimeoutRegisters {
            ci: port_read(abar, port, PORT_CI),
            port_is: port_read(abar, port, PORT_IS),
            tfd: port_read(abar, port, PORT_TFD),
            hba_is: hba_read(abar, HBA_IS),
            acked_errors: 0,
        });
    let ghc = hba_read(abar, HBA_GHC);
    let port_ie = port_read(abar, port, PORT_IE);
    let port_cmd = port_read(abar, port, PORT_CMD);
    let serr = port_read(abar, port, PORT_SERR);
    let isr_count = AHCI_ISR_COUNT.load(Ordering::Relaxed);
    #[cfg(target_arch = "aarch64")]
    let (ahci_spi, gic_pending, gic_active, pend_snap) = {
        use crate::arch_impl::aarch64::gic;
        let spi = AHCI_IRQ.load(Ordering::Relaxed);
        let p = if spi != 0 {
            gic::is_pending(spi)
        } else {
            false
        };
        let a = if spi != 0 { gic::is_active(spi) } else { false };
        let snap = gic::snapshot_pending_spis();
        (spi, p, a, snap)
    };
    #[cfg(not(target_arch = "aarch64"))]
    let (ahci_spi, gic_pending, gic_active, pend_snap) = (0u32, false, false, [0u32; 3]);
    let daif: u64;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack));
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        daif = 0;
    }
    #[cfg(target_arch = "aarch64")]
    let timeout_cpu: u64 = {
        let mpidr: u64;
        unsafe {
            core::arch::asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack));
        }
        mpidr & 0xFF
    };
    crate::serial_println!(
        "[ahci] Port {} TIMEOUT ({}s): CI={:#x} IS={:#x} TFD={:#x} HBA_IS={:#x}",
        port,
        AHCI_TIMEOUT_SECS,
        ci,
        is,
        tfd,
        hba_is_timeout
    );
    trace_command_event(port, cmd_num, 0, EventKind::Timeout, ci, is, tfd, hba_is_timeout);
    let _ = COMMAND_HISTORY[port].dump_once(port, &mut CommandHistorySerial);
    crate::serial_println!(
        "[ahci]   GHC={:#x} PORT_IE={:#x} CMD={:#x} SERR={:#x} acked_errors={:#x}",
        ghc,
        port_ie,
        port_cmd,
        serr,
        acked_errors
    );
    crate::serial_println!(
        "[ahci]   GIC: SPI{} pend={} act={} DAIF={:#x} pend_snap=[{:#x},{:#x},{:#x}]",
        ahci_spi,
        gic_pending,
        gic_active,
        daif,
        pend_snap[0],
        pend_snap[1],
        pend_snap[2]
    );
    crate::serial_println!(
        "[ahci]   isr_count={} cmd#={} completion_done={}",
        isr_count,
        cmd_num,
        if port < MAX_PORTS {
            AHCI_COMPLETIONS[port][0].done.load(Ordering::Relaxed)
        } else {
            0
        },
    );
    crate::serial_println!(
        "[ahci]   port_isr_hits=[{},{}] complete_hits=[{},{}]",
        AHCI_ISR_PORT_HIT[0].load(Ordering::Relaxed),
        AHCI_ISR_PORT_HIT[1].load(Ordering::Relaxed),
        AHCI_ISR_COMPLETE_HIT[0].load(Ordering::Relaxed),
        AHCI_ISR_COMPLETE_HIT[1].load(Ordering::Relaxed),
    );
    crate::serial_println!(
        "[ahci]   last_port1_IS={:#x} last_port1_cmd_num={}",
        AHCI_LAST_ISR_PORT1_IS.load(Ordering::Relaxed),
        AHCI_LAST_ISR_PORT1_CMD_NUM.load(Ordering::Relaxed),
    );
    #[cfg(target_arch = "aarch64")]
    crate::serial_println!(
        "[ahci]   isr_last_hw_cpu={}",
        AHCI_ISR_LAST_MPIDR.load(Ordering::Relaxed),
    );
    #[cfg(target_arch = "aarch64")]
    crate::serial_println!(
        "[ahci]   isr_last_elr={:#x} isr_last_spsr={:#x}",
        AHCI_ISR_LAST_ELR.load(Ordering::Relaxed),
        AHCI_ISR_LAST_SPSR.load(Ordering::Relaxed),
    );
    // CPU 0 timer ELR and breadcrumb from timer_interrupt.rs
    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::timer_interrupt::{
            CPU0_BREADCRUMB_CTL, CPU0_BREADCRUMB_ELR_SLOT, CPU0_BREADCRUMB_ID, CPU0_BREADCRUMB_SP,
            CPU0_DISPATCH_ELR, CPU0_DISPATCH_SPSR, CPU0_DISPATCH_TID, CPU0_LAST_TIMER_ELR,
        };
        crate::serial_println!(
            "[ahci]   cpu0_last_timer_elr={:#x} cpu0_breadcrumb={} ctl={:#x} sp={:#x} elr_slot={:#x}",
            CPU0_LAST_TIMER_ELR.load(Ordering::Relaxed),
            CPU0_BREADCRUMB_ID.load(Ordering::Relaxed),
            CPU0_BREADCRUMB_CTL.load(Ordering::Relaxed),
            CPU0_BREADCRUMB_SP.load(Ordering::Relaxed),
            CPU0_BREADCRUMB_ELR_SLOT.load(Ordering::Relaxed),
        );
        crate::serial_println!(
            "[ahci]   cpu0_dispatch: tid={} elr={:#x} spsr={:#x}",
            CPU0_DISPATCH_TID.load(Ordering::Relaxed),
            CPU0_DISPATCH_ELR.load(Ordering::Relaxed),
            CPU0_DISPATCH_SPSR.load(Ordering::Relaxed),
        );
        let spsr = CPU0_DISPATCH_SPSR.load(Ordering::Relaxed);
        let spsr_after_bic = spsr & !0xC0u64;
        crate::serial_println!(
            "[ahci]   cpu0_dispatch_spsr_after_bic={:#x} DAIF_bits={:#x}",
            spsr_after_bic,
            (spsr_after_bic >> 6) & 0xF,
        );
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(interface) = crate::arch_impl::aarch64::gic::system_register_cpu_interface() {
        let pmr = interface.priority_mask();
        let rpr = interface.running_priority();
        let igrpen1 = interface.group1_enable();
        let icc_ctlr = interface.control();
        let bpr1 = interface.group1_binary_point();
        let last_pmr = AHCI_ISR_LAST_PMR.load(Ordering::Relaxed);
        crate::serial_println!(
            "[ahci]   PMR={:#x} RPR={:#x} IGRPEN1={:#x} ICC_CTLR={:#x} BPR1={:#x} isr_last_pmr={:#x}",
            pmr, rpr, igrpen1, icc_ctlr, bpr1, last_pmr,
        );
    }
    // Read GICD_ISENABLER1 to confirm SPI34 is still enabled at distributor
    #[cfg(target_arch = "aarch64")]
    {
        // GICD_ISENABLER1 at offset 0x104 covers SPIs 32-63
        // SPI34 = bit 2 (34 - 32 = 2)
        let gicd_isenabler1 = ahci_gicd_read_u32(0x104);
        let spi34_enabled = (gicd_isenabler1 >> 2) & 1;
        crate::serial_println!(
            "[ahci]   GICD_ISENABLER1={:#x} SPI34_enabled={}",
            gicd_isenabler1,
            spi34_enabled,
        );
    }
    // Read CPU 0's GICR PPI enable and pending state (redistributor-level)
    #[cfg(target_arch = "aarch64")]
    {
        let cpu0_ppi_enable = crate::arch_impl::aarch64::gic::read_gicr_isenabler0(0);
        let ppi27_enabled = (cpu0_ppi_enable >> 27) & 1;
        crate::serial_println!(
            "[ahci]   CPU0_GICR_ISENABLER0={:#010x} PPI27_enabled={}",
            cpu0_ppi_enable,
            ppi27_enabled,
        );
        let cpu0_ppi_pending = crate::arch_impl::aarch64::gic::read_gicr_ispendr0(0);
        let ppi27_pending = (cpu0_ppi_pending >> 27) & 1;
        crate::serial_println!(
            "[ahci]   CPU0_GICR_ISPENDR0={:#010x} PPI27_pending={}",
            cpu0_ppi_pending,
            ppi27_pending,
        );
    }
    #[cfg(target_arch = "aarch64")]
    {
        let ppi27_priority = crate::arch_impl::aarch64::gic::read_gicr_priority_cpu0(27);
        let spi34_priority = {
            // SPI 34 priority is in GICD_IPRIORITYR[34]
            let reg = ahci_gicd_read_u32(0x400 + (34 / 4) * 4); // GICD_IPRIORITYR base = 0x400
            ((reg >> ((34 % 4) * 8)) & 0xFF) as u8
        };
        crate::serial_println!(
            "[ahci]   PPI27_priority={:#x} SPI34_priority={:#x} PMR=0xf8",
            ppi27_priority,
            spi34_priority,
        );
    }
    // Per-CPU SPSR_EL1 snapshots from the timer tick handler.
    // SPSR_EL1 is the saved PSTATE from before the interrupt was taken.
    // Bits [9:6] = pre-interrupt DAIF mask.  If bit 7 (I) is set, the CPU
    // was running with IRQs masked when it was interrupted by the timer.
    // TIMER_TICK_COUNT detects if a CPU stopped receiving timer interrupts entirely.
    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::timer_interrupt::{TIMER_TICK_COUNT, TIMER_TICK_DAIF};
        crate::serial_println!(
            "[ahci]   timeout_cpu={} cpu_spsr=[{:#x},{:#x},{:#x},{:#x},{:#x},{:#x},{:#x},{:#x}]",
            timeout_cpu,
            TIMER_TICK_DAIF[0].load(Ordering::Relaxed),
            TIMER_TICK_DAIF[1].load(Ordering::Relaxed),
            TIMER_TICK_DAIF[2].load(Ordering::Relaxed),
            TIMER_TICK_DAIF[3].load(Ordering::Relaxed),
            TIMER_TICK_DAIF[4].load(Ordering::Relaxed),
            TIMER_TICK_DAIF[5].load(Ordering::Relaxed),
            TIMER_TICK_DAIF[6].load(Ordering::Relaxed),
            TIMER_TICK_DAIF[7].load(Ordering::Relaxed),
        );
        crate::serial_println!(
            "[ahci]   tick_count=[{},{},{},{},{},{},{},{}]",
            TIMER_TICK_COUNT[0].load(Ordering::Relaxed),
            TIMER_TICK_COUNT[1].load(Ordering::Relaxed),
            TIMER_TICK_COUNT[2].load(Ordering::Relaxed),
            TIMER_TICK_COUNT[3].load(Ordering::Relaxed),
            TIMER_TICK_COUNT[4].load(Ordering::Relaxed),
            TIMER_TICK_COUNT[5].load(Ordering::Relaxed),
            TIMER_TICK_COUNT[6].load(Ordering::Relaxed),
            TIMER_TICK_COUNT[7].load(Ordering::Relaxed),
        );
        use crate::arch_impl::aarch64::timer_interrupt::{TIMER_TICK_HW_COUNT, TIMER_TICK_HW_CPU};
        crate::serial_println!(
            "[ahci]   hw_tick_count=[{},{},{},{},{},{},{},{}]",
            TIMER_TICK_HW_COUNT[0].load(Ordering::Relaxed),
            TIMER_TICK_HW_COUNT[1].load(Ordering::Relaxed),
            TIMER_TICK_HW_COUNT[2].load(Ordering::Relaxed),
            TIMER_TICK_HW_COUNT[3].load(Ordering::Relaxed),
            TIMER_TICK_HW_COUNT[4].load(Ordering::Relaxed),
            TIMER_TICK_HW_COUNT[5].load(Ordering::Relaxed),
            TIMER_TICK_HW_COUNT[6].load(Ordering::Relaxed),
            TIMER_TICK_HW_COUNT[7].load(Ordering::Relaxed),
        );
        crate::serial_println!(
            "[ahci]   sw_to_hw_map=[{},{},{},{},{},{},{},{}]",
            TIMER_TICK_HW_CPU[0].load(Ordering::Relaxed),
            TIMER_TICK_HW_CPU[1].load(Ordering::Relaxed),
            TIMER_TICK_HW_CPU[2].load(Ordering::Relaxed),
            TIMER_TICK_HW_CPU[3].load(Ordering::Relaxed),
            TIMER_TICK_HW_CPU[4].load(Ordering::Relaxed),
            TIMER_TICK_HW_CPU[5].load(Ordering::Relaxed),
            TIMER_TICK_HW_CPU[6].load(Ordering::Relaxed),
            TIMER_TICK_HW_CPU[7].load(Ordering::Relaxed),
        );
        // Per-CPU CNTV_CTL_EL0 snapshots from the last timer tick on each CPU.
        // Bit 0 = ENABLE, Bit 1 = IMASK, Bit 2 = ISTATUS.
        // If CPU 0's value has ENABLE=0 or IMASK=1, the timer was silently killed.
        use crate::arch_impl::aarch64::timer_interrupt::TIMER_TICK_CNTV_CTL;
        crate::serial_println!(
            "[ahci]   timer_ctl=[{:#x},{:#x},{:#x},{:#x},{:#x},{:#x},{:#x},{:#x}]",
            TIMER_TICK_CNTV_CTL[0].load(Ordering::Relaxed),
            TIMER_TICK_CNTV_CTL[1].load(Ordering::Relaxed),
            TIMER_TICK_CNTV_CTL[2].load(Ordering::Relaxed),
            TIMER_TICK_CNTV_CTL[3].load(Ordering::Relaxed),
            TIMER_TICK_CNTV_CTL[4].load(Ordering::Relaxed),
            TIMER_TICK_CNTV_CTL[5].load(Ordering::Relaxed),
            TIMER_TICK_CNTV_CTL[6].load(Ordering::Relaxed),
            TIMER_TICK_CNTV_CTL[7].load(Ordering::Relaxed),
        );
        // Per-CPU idle loop iteration counters.
        // If CPU 0's idle_count is advancing but tick_count is frozen, CPU 0 IS
        // executing WFI but the timer interrupt isn't being delivered.
        use crate::arch_impl::aarch64::timer_interrupt::IDLE_LOOP_COUNT;
        crate::serial_println!(
            "[ahci]   idle_count=[{},{},{},{},{},{},{},{}]",
            IDLE_LOOP_COUNT[0].load(Ordering::Relaxed),
            IDLE_LOOP_COUNT[1].load(Ordering::Relaxed),
            IDLE_LOOP_COUNT[2].load(Ordering::Relaxed),
            IDLE_LOOP_COUNT[3].load(Ordering::Relaxed),
            IDLE_LOOP_COUNT[4].load(Ordering::Relaxed),
            IDLE_LOOP_COUNT[5].load(Ordering::Relaxed),
            IDLE_LOOP_COUNT[6].load(Ordering::Relaxed),
            IDLE_LOOP_COUNT[7].load(Ordering::Relaxed),
        );
    }
    // Per-CPU sync exception counter: detects infinite fault loops (e.g., ERET
    // to unmapped page -> instruction abort -> ERET -> repeat).
    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::exception::{
            CPU0_LAST_SYNC_ELR, CPU0_LAST_SYNC_ESR, CPU0_LAST_SYNC_FAR, SYNC_EXCEPTION_COUNT,
        };
        crate::serial_println!(
            "[ahci]   sync_exc_count=[{},{},{},{},{},{},{},{}]",
            SYNC_EXCEPTION_COUNT[0].load(Ordering::Relaxed),
            SYNC_EXCEPTION_COUNT[1].load(Ordering::Relaxed),
            SYNC_EXCEPTION_COUNT[2].load(Ordering::Relaxed),
            SYNC_EXCEPTION_COUNT[3].load(Ordering::Relaxed),
            SYNC_EXCEPTION_COUNT[4].load(Ordering::Relaxed),
            SYNC_EXCEPTION_COUNT[5].load(Ordering::Relaxed),
            SYNC_EXCEPTION_COUNT[6].load(Ordering::Relaxed),
            SYNC_EXCEPTION_COUNT[7].load(Ordering::Relaxed),
        );
        crate::serial_println!(
            "[ahci]   cpu0_last_sync: esr={:#x} far={:#x} elr={:#x}",
            CPU0_LAST_SYNC_ESR.load(Ordering::Relaxed),
            CPU0_LAST_SYNC_FAR.load(Ordering::Relaxed),
            CPU0_LAST_SYNC_ELR.load(Ordering::Relaxed),
        );
    }
    // Read THIS CPU's timer hardware registers (per-CPU, so this is the
    // timeout thread's CPU, not necessarily CPU 0).
    #[cfg(target_arch = "aarch64")]
    {
        let (cntv_ctl, cntv_tval, cntp_ctl, cntp_tval, cntfrq): (u64, u64, u64, u64, u64);
        unsafe {
            core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) cntv_ctl, options(nomem, nostack));
            core::arch::asm!("mrs {}, cntv_tval_el0", out(reg) cntv_tval, options(nomem, nostack));
            core::arch::asm!("mrs {}, cntp_ctl_el0", out(reg) cntp_ctl, options(nomem, nostack));
            core::arch::asm!("mrs {}, cntp_tval_el0", out(reg) cntp_tval, options(nomem, nostack));
            core::arch::asm!("mrs {}, cntfrq_el0", out(reg) cntfrq, options(nomem, nostack));
        }
        crate::serial_println!(
            "[ahci]   timer: CNTV_CTL={:#x} CNTV_TVAL={} CNTP_CTL={:#x} CNTP_TVAL={} CNTFRQ={}",
            cntv_ctl,
            cntv_tval as i64,
            cntp_ctl,
            cntp_tval as i64,
            cntfrq,
        );
        crate::serial_println!(
            "[ahci]   timer: TICKS_PER_INTERRUPT={}",
            crate::arch_impl::aarch64::timer_interrupt::TICKS_PER_INTERRUPT
                .load(core::sync::atomic::Ordering::Relaxed),
        );
    }
    // CPU 0's last CVAL and CNTVCT from the timer handler, plus current CNTVCT.
    // delta = cntvct_now - cval: positive = timer expired long ago, negative = CVAL in future.
    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::timer_interrupt::{CPU0_LAST_CNTVCT, CPU0_LAST_CVAL};
        // Read current CNTVCT (shared across all CPUs, so valid from any CPU)
        let current_cntvct: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntvct_el0", out(reg) current_cntvct, options(nomem, nostack));
        }
        let cpu0_cval = CPU0_LAST_CVAL.load(Ordering::Relaxed);
        let cpu0_cntvct_at_arm = CPU0_LAST_CNTVCT.load(Ordering::Relaxed);
        let delta = current_cntvct.wrapping_sub(cpu0_cval);
        crate::serial_println!(
            "[ahci]   cpu0_timer: cval={} cntvct_at_arm={} cntvct_now={} delta={} ({}ms)",
            cpu0_cval,
            cpu0_cntvct_at_arm,
            current_cntvct,
            delta as i64,
            delta / 24000,
        );
    }
    // CPU 0 idle-loop GIC/timer register snapshots: these are read ON CPU 0
    // inside idle_loop_arm64, so they reflect CPU 0's actual ICC register state.
    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::context_switch::{
            CPU0_IDLE_CNTVCT, CPU0_IDLE_CNTV_CTL, CPU0_IDLE_CNTV_CVAL, CPU0_IDLE_DAIF,
            CPU0_IDLE_IGRPEN1, CPU0_IDLE_ITERATIONS, CPU0_IDLE_PMR,
        };
        let cval = CPU0_IDLE_CNTV_CVAL.load(Ordering::Relaxed);
        let cntvct = CPU0_IDLE_CNTVCT.load(Ordering::Relaxed);
        crate::serial_println!(
            "[ahci]   cpu0_idle: iters={} daif={:#x} pmr={:#x} igrpen1={:#x} cntv_ctl={:#x}",
            CPU0_IDLE_ITERATIONS.load(Ordering::Relaxed),
            CPU0_IDLE_DAIF.load(Ordering::Relaxed),
            CPU0_IDLE_PMR.load(Ordering::Relaxed),
            CPU0_IDLE_IGRPEN1.load(Ordering::Relaxed),
            CPU0_IDLE_CNTV_CTL.load(Ordering::Relaxed),
        );
        crate::serial_println!(
            "[ahci]   cpu0_idle: cval={} cntvct={} delta={} ({}ms)",
            cval,
            cntvct,
            cntvct.wrapping_sub(cval) as i64,
            cntvct.wrapping_sub(cval) / 24000,
        );
        if !AHCI_TIMEOUT_TRACE_DUMPED.swap(true, Ordering::Relaxed) {
            crate::serial_println!("[ahci]   dumping trace buffer cpu0");
            crate::tracing::dump_buffer(0);
            if timeout_cpu != 0 {
                crate::serial_println!("[ahci]   dumping trace buffer timeout_cpu={}", timeout_cpu);
                crate::tracing::dump_buffer(timeout_cpu as usize);
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn ahci_gicd_read_u32(offset: usize) -> u32 {
    unsafe {
        let base = crate::platform_config::gicd_base_phys() as usize;
        let addr = (HHDM_BASE as usize + base + offset) as *const u32;
        core::ptr::read_volatile(addr)
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn ahci_gicd_read_u64(offset: usize) -> u64 {
    let lo = ahci_gicd_read_u32(offset) as u64;
    let hi = ahci_gicd_read_u32(offset + 4) as u64;
    lo | (hi << 32)
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn ahci_gic_irq_enabled(spi: u32) -> bool {
    if spi < 32 {
        return false;
    }
    let reg_index = (spi / 32) as usize;
    let bit = spi % 32;
    (ahci_gicd_read_u32(AHCI_GICD_ISENABLER + reg_index * 4) & (1 << bit)) != 0
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn ahci_gic_irq_pending(spi: u32) -> bool {
    if spi < 32 {
        return false;
    }
    let reg_index = (spi / 32) as usize;
    let bit = spi % 32;
    (ahci_gicd_read_u32(AHCI_GICD_ISPENDR + reg_index * 4) & (1 << bit)) != 0
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn ahci_gic_irq_priority(spi: u32) -> u8 {
    if spi == 0 {
        return 0;
    }
    let reg_index = (spi / 4) as usize;
    let byte_index = spi % 4;
    let reg = ahci_gicd_read_u32(AHCI_GICD_IPRIORITYR + reg_index * 4);
    ((reg >> (byte_index * 8)) & 0xff) as u8
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn ahci_gic_irq_router(spi: u32) -> u64 {
    if spi < 32 {
        return 0;
    }
    ahci_gicd_read_u64(AHCI_GICD_IROUTER + (spi as usize * 8))
}

fn finish_identify(dma_index: usize) -> Result<(geometry::Identify, bool, bool), &'static str> {
    // Order completion before consuming device-written data.
    #[cfg(target_arch = "x86_64")]
    core::sync::atomic::fence(Ordering::SeqCst);
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }

    let dma_lock = PORT_DMA.lock();
    let dma = dma_lock[dma_index].as_ref().ok_or("AHCI: no DMA memory")?;
    let data = &dma.dma_bufs[0][..IDENTIFY_BYTES];
    dma_cache_invalidate(data.as_ptr(), IDENTIFY_BYTES);
    let (supported, enabled) = identify::write_cache(data);
    Ok((geometry::parse(data)?, supported, enabled))
}

impl AhciController {
    fn identify_device(&self, port: usize, dma_index: usize) -> Result<(geometry::Identify, bool, bool), &'static str> {
        ensure_port_ready(self.abar_virt, port)?;
        let token = self.setup_identify(port, dma_index, own_command_io()?)?;
        wait_cmd_slot0(token)?;
        finish_identify(dma_index)
    }

    /// `io` is the caller's context, classified before it took any AHCI lock:
    /// those locks raise the preemption depth, which the classification reads.
    fn setup_identify(&self, port: usize, dma_index: usize, io: IoContext) -> Result<CmdToken, &'static str> {
        self.wait_ready(port)?;
        let mut dma_lock = PORT_DMA.lock();
        let dma = dma_lock[dma_index].as_mut().ok_or("AHCI: no DMA memory")?;

        // Compute physical addresses from the dma reference (see read_sector comment).
        let cmd_table_phys = crate::memory::dma::bus_of(&dma.cmd_tables[0] as *const CmdTable as u64);
        let dma_buf_phys = crate::memory::dma::bus_of(dma.dma_bufs[0].as_ptr() as u64);

        // Command header: CFL=5 (5 dwords = 20 bytes for H2D FIS), 1 PRDT entry
        dma.cmd_list[0].dw0 = (1 << 16) | 5; // PRDTL=1, CFL=5
        dma.cmd_list[0].prdbc = 0;
        dma.cmd_list[0].ctba = cmd_table_phys as u32;
        dma.cmd_list[0].ctbau = (cmd_table_phys >> 32) as u32;

        // Zero the command table
        dma.cmd_tables[0].cfis = [0; 64];
        dma.cmd_tables[0].acmd = [0; 16];

        // Set up H2D FIS for IDENTIFY DEVICE
        dma.cmd_tables[0].cfis[0] = FIS_TYPE_REG_H2D;
        dma.cmd_tables[0].cfis[1] = 0x80; // C bit = 1 (command)
        dma.cmd_tables[0].cfis[2] = ATA_CMD_IDENTIFY;
        dma.cmd_tables[0].cfis[7] = 0; // Device = 0

        // PRDT: point to DMA buffer, 512 bytes
        dma.cmd_tables[0].prdt[0].dba = dma_buf_phys as u32;
        dma.cmd_tables[0].prdt[0].dbau = (dma_buf_phys >> 32) as u32;
        dma.cmd_tables[0].prdt[0]._reserved = 0;
        dma.cmd_tables[0].prdt[0].dbc = (IDENTIFY_BYTES as u32 - 1) | (1 << 31); // byte count - 1, IOC

        // Ensure CPU writes are visible to the DMA device
        core::sync::atomic::fence(Ordering::SeqCst);
        {
            let dma_ptr = &**dma as *const PortDmaMem as *const u8;
            dma_cache_clean(dma_ptr, core::mem::size_of::<PortDmaMem>());
        }

        drop(dma_lock);

        self.setup_cmd_slot0(port, dma_index, IDENTIFY_BYTES as u32, io)
    }

    /// Set up a multi-sector read DMA command and issue PORT_CI.
    ///
    /// Returns a `CmdToken` for the caller to pass to `wait_cmd_slot0()`
    /// WITH NO LOCKS HELD.  Also returns the byte count so the caller can
    /// call `finish_read_sectors()` after the wait.
    ///
    /// # Preconditions
    /// Called while holding the `AHCI_CONTROLLER` lock.  The DMA lock is
    /// acquired and released internally (not held across PORT_CI).
    fn setup_read_sectors(
        &self,
        port: usize,
        dma_index: usize,
        lba: u64,
        count: u16,
        logical_bytes: usize,
        io: IoContext,
    ) -> Result<(CmdToken, usize), AhciReadError> {
        let byte_count = usize::from(count) * logical_bytes;
        if byte_count == 0 || byte_count > DMA_BUFFER_BYTES {
            return Err(AhciReadError::Setup("AHCI: invalid sector count"));
        }

        self.wait_ready(port).map_err(AhciReadError::Setup)?;

        {
            let mut dma_lock = PORT_DMA.lock();
            let dma = dma_lock[dma_index].as_mut().ok_or(AhciReadError::Setup("AHCI: no DMA memory"))?;

            // Compute physical addresses from the dma reference.
            let cmd_table_phys = crate::memory::dma::bus_of(&dma.cmd_tables[0] as *const CmdTable as u64);
            let dma_buf_phys = crate::memory::dma::bus_of(dma.dma_bufs[0].as_ptr() as u64);

            // Command header: CFL=5, PRDTL=1, not a write
            dma.cmd_list[0].dw0 = (1 << 16) | 5;
            dma.cmd_list[0].prdbc = 0;
            dma.cmd_list[0].ctba = cmd_table_phys as u32;
            dma.cmd_list[0].ctbau = (cmd_table_phys >> 32) as u32;

            // Zero CFIS
            dma.cmd_tables[0].cfis = [0; 64];

            // H2D FIS: READ DMA EXT
            dma.cmd_tables[0].cfis[0] = FIS_TYPE_REG_H2D;
            dma.cmd_tables[0].cfis[1] = 0x80; // C bit
            dma.cmd_tables[0].cfis[2] = ATA_CMD_READ_DMA_EXT;
            dma.cmd_tables[0].cfis[3] = 0; // Features
            dma.cmd_tables[0].cfis[4] = lba as u8;
            dma.cmd_tables[0].cfis[5] = (lba >> 8) as u8;
            dma.cmd_tables[0].cfis[6] = (lba >> 16) as u8;
            dma.cmd_tables[0].cfis[7] = 0x40; // Device: LBA mode
            dma.cmd_tables[0].cfis[8] = (lba >> 24) as u8;
            dma.cmd_tables[0].cfis[9] = (lba >> 32) as u8;
            dma.cmd_tables[0].cfis[10] = (lba >> 40) as u8;
            dma.cmd_tables[0].cfis[12] = count as u8;
            dma.cmd_tables[0].cfis[13] = (count >> 8) as u8;

            // Single PRDT entry.
            dma.cmd_tables[0].prdt[0].dba = dma_buf_phys as u32;
            dma.cmd_tables[0].prdt[0].dbau = (dma_buf_phys >> 32) as u32;
            dma.cmd_tables[0].prdt[0]._reserved = 0;
            dma.cmd_tables[0].prdt[0].dbc = (byte_count as u32 - 1) | (1 << 31);

            // Flush CPU caches so the device sees the DMA descriptors.
            core::sync::atomic::fence(Ordering::SeqCst);
            let dma_ptr = &**dma as *const PortDmaMem as *const u8;
            dma_cache_clean(dma_ptr, core::mem::size_of::<PortDmaMem>());
        } // DMA lock released

        let token = self.setup_cmd_slot0(port, dma_index, byte_count as u32, io)
            .map_err(AhciReadError::Issue)?;
        Ok((token, byte_count))
    }

    /// Set up a write DMA command of whole logical sectors and issue PORT_CI.
    ///
    /// Returns a `CmdToken`; caller waits with `wait_cmd_slot0()` after
    /// releasing the `AHCI_CONTROLLER` lock.
    fn setup_write_sectors(
        &self,
        port: usize,
        dma_index: usize,
        lba: u64,
        buffer: &[u8],
        logical_bytes: usize,
        io: IoContext,
    ) -> Result<CmdToken, &'static str> {
        let count = buffer.len() / logical_bytes;
        if count == 0 || buffer.len() > DMA_BUFFER_BYTES || buffer.len() % logical_bytes != 0 {
            return Err("AHCI: invalid sector count");
        }
        self.wait_ready(port)?;

        {
            let mut dma_lock = PORT_DMA.lock();
            let dma = dma_lock[dma_index].as_mut().ok_or("AHCI: no DMA memory")?;

            let cmd_table_phys = crate::memory::dma::bus_of(&dma.cmd_tables[0] as *const CmdTable as u64);
            let dma_buf_phys = crate::memory::dma::bus_of(dma.dma_bufs[0].as_ptr() as u64);

            // Copy data to DMA buffer slot 0.
            dma.dma_bufs[0][..buffer.len()].copy_from_slice(buffer);

            // Command header: CFL=5, PRDTL=1, Write bit set (bit 6)
            dma.cmd_list[0].dw0 = (1 << 16) | (1 << 6) | 5;
            dma.cmd_list[0].prdbc = 0;
            dma.cmd_list[0].ctba = cmd_table_phys as u32;
            dma.cmd_list[0].ctbau = (cmd_table_phys >> 32) as u32;

            dma.cmd_tables[0].cfis = [0; 64];
            dma.cmd_tables[0].cfis[0] = FIS_TYPE_REG_H2D;
            dma.cmd_tables[0].cfis[1] = 0x80;
            dma.cmd_tables[0].cfis[2] = ATA_CMD_WRITE_DMA_EXT;
            dma.cmd_tables[0].cfis[3] = 0;
            dma.cmd_tables[0].cfis[4] = lba as u8;
            dma.cmd_tables[0].cfis[5] = (lba >> 8) as u8;
            dma.cmd_tables[0].cfis[6] = (lba >> 16) as u8;
            dma.cmd_tables[0].cfis[7] = 0x40;
            dma.cmd_tables[0].cfis[8] = (lba >> 24) as u8;
            dma.cmd_tables[0].cfis[9] = (lba >> 32) as u8;
            dma.cmd_tables[0].cfis[10] = (lba >> 40) as u8;
            dma.cmd_tables[0].cfis[12] = count as u8;
            dma.cmd_tables[0].cfis[13] = (count >> 8) as u8;

            dma.cmd_tables[0].prdt[0].dba = dma_buf_phys as u32;
            dma.cmd_tables[0].prdt[0].dbau = (dma_buf_phys >> 32) as u32;
            dma.cmd_tables[0].prdt[0]._reserved = 0;
            dma.cmd_tables[0].prdt[0].dbc = (buffer.len() as u32 - 1) | (1 << 31);

            core::sync::atomic::fence(Ordering::SeqCst);
            let dma_ptr = &**dma as *const PortDmaMem as *const u8;
            dma_cache_clean(dma_ptr, core::mem::size_of::<PortDmaMem>());
        } // DMA lock released

        self.setup_cmd_slot0(port, dma_index, buffer.len() as u32, io)
    }

    /// Set up a FLUSH CACHE EXT command and issue PORT_CI.
    ///
    /// Returns a `CmdToken`; caller waits with `wait_cmd_slot0()` after
    /// releasing the `AHCI_CONTROLLER` lock.
    fn setup_flush_port(&self, port: usize, dma_index: usize, io: IoContext) -> Result<CmdToken, &'static str> {
        self.wait_ready(port)?;

        {
            let mut dma_lock = PORT_DMA.lock();
            let dma = dma_lock[dma_index].as_mut().ok_or("AHCI: no DMA memory")?;

            let cmd_table_phys = crate::memory::dma::bus_of(&dma.cmd_tables[0] as *const CmdTable as u64);

            // Command header: CFL=5, PRDTL=0 (no data transfer)
            dma.cmd_list[0].dw0 = 5;
            dma.cmd_list[0].prdbc = 0;
            dma.cmd_list[0].ctba = cmd_table_phys as u32;
            dma.cmd_list[0].ctbau = (cmd_table_phys >> 32) as u32;

            dma.cmd_tables[0].cfis = [0; 64];
            dma.cmd_tables[0].cfis[0] = FIS_TYPE_REG_H2D;
            dma.cmd_tables[0].cfis[1] = 0x80;
            dma.cmd_tables[0].cfis[2] = ATA_CMD_FLUSH_EXT;
            dma.cmd_tables[0].cfis[7] = 0x40;

            core::sync::atomic::fence(Ordering::SeqCst);
            let dma_ptr = &**dma as *const PortDmaMem as *const u8;
            dma_cache_clean(dma_ptr, core::mem::size_of::<PortDmaMem>());
        } // DMA lock released

        self.setup_cmd_slot0(port, dma_index, 0, io)
    }
}

/// The HBA writes PRDBC before dropping PxCI for a non-queued command
/// (AHCI 1.3.1, section 5.4.1). Order the register read before the DMA read.
fn read_prdbc(dma_index: usize) -> Result<u32, &'static str> {
    #[cfg(target_arch = "x86_64")]
    core::sync::atomic::fence(Ordering::SeqCst);
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }

    let dma_lock = PORT_DMA.lock();
    let dma = dma_lock[dma_index].as_ref().ok_or("AHCI: no DMA command header")?;
    let prdbc = &raw const dma.cmd_list[0].prdbc;
    // Although CmdHeader is packed, PRDBC is a dword at offset 4 in the
    // page-aligned PortDmaMem command list.
    dma_cache_invalidate(prdbc.cast(), core::mem::size_of::<u32>());
    Ok(unsafe { core::ptr::read_volatile(prdbc) })
}

/// Copy read data from the DMA buffer to the caller's buffer, with cache
/// maintenance.  Called AFTER `wait_cmd_slot0()` succeeds.
///
/// # Safety
/// Caller must ensure no DMA is in flight for this port/dma_index when called.
fn finish_read_sectors(
    dma_index: usize,
    byte_count: usize,
    buffer: &mut [u8],
) -> Result<(), &'static str> {
    if buffer.len() < byte_count {
        return Err("AHCI: buffer too small in finish");
    }

    // DSB SY: order the completion signal (device memory) before the cache
    // maintenance below.  Without this, ARM64 may speculatively load stale
    // data from dma_bufs[0] before the civac instruction clears the cache line.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }

    let dma_lock = PORT_DMA.lock();
    let dma = dma_lock[dma_index]
        .as_ref()
        .ok_or("AHCI: no DMA memory in finish")?;
    {
        let buf_ptr = dma.dma_bufs[0].as_ptr();
        dma_cache_invalidate(buf_ptr, byte_count);
    }
    buffer[..byte_count].copy_from_slice(&dma.dma_bufs[0][..byte_count]);
    Ok(())
}

// =============================================================================
// MSI Interrupt Support
// =============================================================================

/// Set up PCI MSI-X or MSI for the AHCI controller through GICv2m.
///
/// Tries MSI-X first (capability 0x11), then MSI (capability 0x05).
///
/// The allocated SPI is stored in `AHCI_IRQ` and the GIC is configured, but
/// the SPI is enabled here immediately. AHCI commands are serialised by the
/// `AHCI_CONTROLLER` mutex, so there is no risk of an interrupt storm during
/// subsequent port initialisation.
///
/// Returns the allocated SPI, or 0 if no MSI support is available.
#[cfg(target_arch = "aarch64")]
fn setup_ahci_msi(pci_dev: &pci::Device) -> u32 {
    use crate::arch_impl::aarch64::gic;

    // Dump PCI capabilities for diagnostic visibility.
    pci_dev.dump_capabilities();

    // Step 1: Probe GICv2m (needed for both MSI-X and MSI).
    const PARALLELS_GICV2M_BASE: u64 = 0x0225_0000;
    let gicv2m_base = crate::platform_config::gicv2m_base_phys();
    let base = if gicv2m_base != 0 {
        gicv2m_base
    } else if crate::platform_config::probe_gicv2m(PARALLELS_GICV2M_BASE) {
        PARALLELS_GICV2M_BASE
    } else {
        crate::serial_println!("[ahci] GICv2m not available, using polling");
        return 0;
    };

    // Step 2: Allocate an SPI from the GICv2m pool.
    let spi = crate::platform_config::allocate_msi_spi();
    if spi == 0 {
        crate::serial_println!("[ahci] No SPIs available, using polling");
        return 0;
    }

    // The MSI message address is the GICv2m doorbell (base + 0x40).
    let msi_address: u64 = base + 0x40;

    // Step 3: Try MSI-X first.
    if let Some(msix_cap) = pci_dev.find_msix_capability() {
        let table_size = pci_dev.msix_table_size(msix_cap);
        crate::serial_println!(
            "[ahci] MSI-X cap at {:#x}: {} vectors",
            msix_cap,
            table_size
        );

        // Program all MSI-X table entries with the same SPI (single-vector).
        for v in 0..table_size {
            pci_dev.configure_msix_entry(msix_cap, v, msi_address, spi);
        }

        gic::configure_spi_edge_triggered(spi);
        pci_dev.enable_msix(msix_cap);
        pci_dev.disable_intx();

        // Enable the SPI immediately — AHCI commands are serialised by the
        // controller mutex so there is no interrupt storm risk.
        gic::clear_spi_pending(spi);
        gic::enable_spi(spi);

        AHCI_IRQ.store(spi, Ordering::Release);
        crate::serial_println!(
            "[ahci] MSI-X enabled: SPI {} doorbell={:#x} vectors={}",
            spi,
            msi_address,
            table_size
        );
        return spi;
    }

    // Step 4: Fall back to plain MSI.
    if let Some(msi_cap) = pci_dev.find_msi_capability() {
        pci_dev.configure_msi(msi_cap, msi_address as u32, spi as u16);
        gic::configure_spi_edge_triggered(spi);
        gic::clear_spi_pending(spi);
        gic::enable_spi(spi);

        AHCI_IRQ.store(spi, Ordering::Release);
        crate::serial_println!("[ahci] MSI configured: SPI={}", spi);
        return spi;
    }

    crate::serial_println!("[ahci] No MSI-X or MSI capability found, using polling");
    0
}

/// Probe for a wired SPI used by a platform AHCI controller.
///
/// Platform AHCI (not on PCI) cannot use MSI. Instead, the HBA drives a
/// wired interrupt line to a GIC SPI. We discover which SPI by:
///
/// 1. Snapshot GICD_ISPENDR for SPIs 32-127 (baseline).
/// 2. Issue a fresh IDENTIFY DEVICE command and poll for DMA completion
///    WITHOUT clearing PORT_IS — the HBA holds its interrupt line asserted
///    as long as PORT_IS has bits set.
/// 3. Snapshot GICD_ISPENDR again while the interrupt line is asserted.
/// 4. Diff the snapshots to find the newly-pending SPI.
/// 5. NOW clear PORT_IS to de-assert the line. Register the SPI.
///
/// The previous version of this probe was buggy: init_port() cleared
/// PORT_IS during IDENTIFY, de-asserting the interrupt before we checked.
/// This version issues its own command with a dedicated completion check
/// that preserves PORT_IS for the probe.
#[cfg(target_arch = "aarch64")]
fn probe_platform_irq(ctrl: &AhciController) {
    use crate::arch_impl::aarch64::gic;

    let abar = ctrl.abar_virt;

    // Find the first SATA port to probe with.
    let probe_port = ctrl.ports.iter().enumerate().find_map(|(i, p)| match p {
        Some(port) if port.geometry.is_some() => Some((i, port.dma_index)),
        _ => None,
    });
    let (port_num, dma_index) = match probe_port {
        Some(p) => p,
        None => {
            crate::serial_println!("[ahci] Platform IRQ probe: no SATA port to probe with");
            return;
        }
    };

    crate::serial_println!(
        "[ahci] IRQ probe: using port {} dma_index {}",
        port_num,
        dma_index
    );

    if ensure_port_ready(abar, port_num).is_err() {
        return;
    }

    // Ensure the port is clean before probing.
    ack_port_interrupt(abar, port_num, 0xFFFF_FFFF);

    // P12 allowlist: bounded ATA taskfile readiness handshake.
    // Linux: ata_wait_after_reset()/ata_wait_ready() in libata-core.c.
    // Cap: 100,000 iterations during platform IRQ probe.
    // Wait for port ready.
    for _ in 0..100_000 {
        let tfd = port_read(abar, port_num, PORT_TFD);
        if (tfd & (PORT_TFD_BSY | PORT_TFD_DRQ)) == 0 {
            break;
        }
        core::hint::spin_loop();
    }

    // Set up an IDENTIFY DEVICE command (same as identify_device but we
    // handle completion manually to preserve PORT_IS).
    {
        let mut dma_lock = PORT_DMA.lock();
        let dma = match dma_lock[dma_index].as_mut() {
            Some(d) => d,
            None => {
                crate::serial_println!("[ahci] IRQ probe: DMA slot {} is None", dma_index);
                return;
            }
        };

        let cmd_table_phys = crate::memory::dma::bus_of(&dma.cmd_tables[0] as *const CmdTable as u64);
        let dma_buf_phys = crate::memory::dma::bus_of(dma.dma_bufs[0].as_ptr() as u64);

        dma.cmd_list[0].dw0 = (1 << 16) | 5;
        dma.cmd_list[0].prdbc = 0;
        dma.cmd_list[0].ctba = cmd_table_phys as u32;
        dma.cmd_list[0].ctbau = (cmd_table_phys >> 32) as u32;

        dma.cmd_tables[0].cfis = [0; 64];
        dma.cmd_tables[0].cfis[0] = FIS_TYPE_REG_H2D;
        dma.cmd_tables[0].cfis[1] = 0x80;
        dma.cmd_tables[0].cfis[2] = ATA_CMD_IDENTIFY;

        dma.cmd_tables[0].prdt[0].dba = dma_buf_phys as u32;
        dma.cmd_tables[0].prdt[0].dbau = (dma_buf_phys >> 32) as u32;
        dma.cmd_tables[0].prdt[0]._reserved = 0;
        dma.cmd_tables[0].prdt[0].dbc = (IDENTIFY_BYTES as u32 - 1) | (1 << 31);

        core::sync::atomic::fence(Ordering::SeqCst);
        let dma_ptr = &**dma as *const PortDmaMem as *const u8;
        dma_cache_clean(dma_ptr, core::mem::size_of::<PortDmaMem>());
    }

    // Snapshot GICD_ISPENDR BEFORE issuing the command.
    let before = gic::snapshot_pending_spis();

    // Issue the command.
    port_write(abar, port_num, PORT_CI, 1);

    // Poll PORT_CI for DMA completion — but do NOT clear PORT_IS.
    // The HBA interrupt line stays asserted while PORT_IS has bits set.
    let (start, freq) = read_cntpct_and_freq();
    let deadline = start + freq * 2; // 2-second probe timeout
    let mut completed = false;
    loop {
        let ci = port_read(abar, port_num, PORT_CI);
        if (ci & 1) == 0 {
            completed = true;
            break;
        }
        let now = read_cntpct();
        if now >= deadline {
            break;
        }
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("wfe", options(nomem, nostack));
        }
    }

    if !completed {
        let ci = port_read(abar, port_num, PORT_CI);
        let tfd = port_read(abar, port_num, PORT_TFD);
        crate::serial_println!(
            "[ahci] Platform IRQ probe: IDENTIFY timed out CI={:#x} TFD={:#x}",
            ci,
            tfd
        );
        recover_failed_command(abar, port_num, true);
        return;
    }

    // Command completed. PORT_IS should have D2H FIS bit set, and the
    // HBA interrupt line should be asserted to the GIC. Snapshot now.
    let after = gic::snapshot_pending_spis();

    // Diagnostic: dump what we see.
    crate::serial_println!(
        "[ahci] IRQ probe: ISPENDR before=[{:#010x}, {:#010x}, {:#010x}] after=[{:#010x}, {:#010x}, {:#010x}]",
        before[0], before[1], before[2], after[0], after[1], after[2]
    );
    let port_is = port_read(abar, port_num, PORT_IS);
    crate::serial_println!(
        "[ahci] IRQ probe: PORT_IS={:#010x} (should have D2H bit set)",
        port_is
    );

    let receipt = command_receipt(abar, port_num);
    if receipt.validate().is_err() || read_prdbc(dma_index) != Ok(IDENTIFY_BYTES as u32) {
        recover_failed_command(abar, port_num, false);
        return;
    }

    // NOW clear PORT_IS to de-assert the interrupt line.
    ack_port_interrupt(abar, port_num, port_is);

    // Diff: find SPIs that are newly pending.
    let known_spis: &[u32] = &[33, 53, 54, 55]; // UART, GPU, NET, XHCI
    let mut found_spi: u32 = 0;

    // First pass: look for SPIs that appeared between before and after.
    for reg in 0..3u32 {
        let diff = after[reg as usize] & !before[reg as usize];
        if diff != 0 {
            let bit = diff.trailing_zeros();
            found_spi = 32 + reg * 32 + bit;
            break;
        }
    }

    // Second pass: if no diff (was already pending in both), look for any
    // unknown pending SPI in the "after" snapshot.
    if found_spi == 0 {
        for reg in 0..3u32 {
            let mut pending = after[reg as usize];
            for &known in known_spis {
                let k_reg = (known - 32) / 32;
                let k_bit = (known - 32) % 32;
                if k_reg == reg {
                    pending &= !(1 << k_bit);
                }
            }
            if pending != 0 {
                let bit = pending.trailing_zeros();
                found_spi = 32 + reg * 32 + bit;
                break;
            }
        }
    }

    if found_spi == 0 {
        crate::serial_println!(
            "[ahci] Platform IRQ probe: no SPI found — using timer-tick polling"
        );
        return;
    }

    crate::serial_println!("[ahci] Platform IRQ probe: discovered SPI {}", found_spi);

    gic::clear_spi_pending(found_spi);
    AHCI_IRQ_EDGE.store(false, Ordering::Release);
    AHCI_IRQ.store(found_spi, Ordering::Release);
    gic::enable_spi(found_spi);
    crate::serial_println!(
        "[ahci] Platform IRQ enabled: SPI {} (wired, level-triggered, CPU0)",
        found_spi
    );
}

/// AHCI interrupt handler — called from the IRQ dispatch in `exception.rs`.
///
/// Reads HBA_IS to identify which port(s) fired, acknowledges the sampled
/// PORT_IS, then derives completions from the per-port active-slot mask and
/// PORT_CI until the port is stable.
///
/// Handles both PCI MSI/MSI-X edge-triggered delivery and platform wired,
/// level-triggered IRQs. AHCI_IRQ_EDGE selects whether the ISR can trust
/// HBA_IS alone or must also scan PORT_IS for all ports.
///
/// This function must be lock-free and allocation-free (called from IRQ context).
const AHCI_CI_COMPLETION_LOOP_LIMIT: u32 = 8;
const AHCI_TRACKED_SLOT_MASK: u32 = (1u32 << AHCI_MAX_CONCURRENT) - 1;

#[inline]
fn slot0_can_retire(ci: u32, port_is: u32, tfd: u32) -> bool {
    ci & 1 == 0
        || port_is & PORT_IRQ_ERROR != 0
        || (port_is & PORT_IRQ_COMPLETE != 0 && tfd & (PORT_TFD_ERR | PORT_TFD_DF) != 0)
}

#[inline]
fn detect_completed_slots(active: u32, ci_after: u32, port_is: u32) -> u32 {
    let active = active & AHCI_TRACKED_SLOT_MASK;

    // Require a hardware completion IRQ signal before declaring any slot done.
    // Without this gate, `active & !ci_after` is ambiguous during the
    // submission window between `PORT_ACTIVE_MASK |= 1` and `port_write(PORT_CI, 1)`:
    // a concurrent or stale ISR can read active=1, CI=0 and falsely conclude
    // the command already completed — stealing the cmd_num and clearing the
    // active bit before hardware is even kicked. The real completion IRQ then
    // finds active=0 and gets dropped, leaving the waiter blocked forever
    // (manifests as `cmd#=N+1, last_port1_cmd_num=N, CI=0, IS=1` at timeout).
    if (port_is & (PORT_IRQ_COMPLETE | PORT_IRQ_ERROR)) == 0 {
        return 0;
    }

    let mut completed = active & !ci_after;

    if completed == 0 && active.count_ones() == 1 {
        // Some HBAs raise the completion/error interrupt before PORT_CI is
        // observed cleared. With exactly one active slot and the completion
        // IRQ signal already gated above, the interrupt still identifies the
        // finished command unambiguously.
        completed = active;
    }

    completed
}

pub fn handle_interrupt() {
    #[cfg(target_arch = "aarch64")]
    use crate::arch_impl::aarch64::gic;

    let irq = AHCI_IRQ.load(Ordering::Relaxed);
    if irq == 0 {
        return;
    }

    let abar = AHCI_ABAR.load(Ordering::Relaxed);
    if abar == 0 {
        return;
    }

    let _count = AHCI_ISR_COUNT.fetch_add(1, Ordering::Relaxed);

    // Snapshot hardware MPIDR Aff0 to verify which physical CPU runs the ISR.
    #[cfg(target_arch = "aarch64")]
    {
        let mpidr: u64;
        unsafe {
            core::arch::asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack));
        }
        AHCI_ISR_LAST_MPIDR.store(mpidr & 0xFF, Ordering::Relaxed);
    }

    // Snapshot the priority mask on CPUs with a GIC system-register interface.
    #[cfg(target_arch = "aarch64")]
    if let Some(interface) = gic::system_register_cpu_interface() {
        AHCI_ISR_LAST_PMR.store(interface.priority_mask(), Ordering::Relaxed);
    }

    // Capture ELR_EL1 and SPSR_EL1 — the interrupted PC and saved PSTATE.
    // These show what CPU 0 was doing when the AHCI ISR fired.
    #[cfg(target_arch = "aarch64")]
    {
        let elr: u64;
        let spsr: u64;
        unsafe {
            core::arch::asm!("mrs {}, elr_el1", out(reg) elr, options(nomem, nostack));
            core::arch::asm!("mrs {}, spsr_el1", out(reg) spsr, options(nomem, nostack));
        }
        AHCI_ISR_LAST_ELR.store(elr, Ordering::Relaxed);
        AHCI_ISR_LAST_SPSR.store(spsr, Ordering::Relaxed);
    }

    // Read the global interrupt status.
    let hba_is = hba_read(abar, HBA_IS);

    // For wired level-triggered interrupts, also check PORT_IS directly.
    // Parallels' platform AHCI may not always set HBA_IS for every completion
    // when using wired interrupts (vs MSI where each message sets HBA_IS).
    #[cfg(target_arch = "aarch64")]
    let check_all = !AHCI_IRQ_EDGE.load(Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    let check_all = false;

    if hba_is == 0 && !check_all {
        return;
    }

    let implemented = AHCI_PORTS_IMPLEMENTED.load(Ordering::Relaxed);
    for port in 0..MAX_PORTS {
        if (implemented & (1 << port)) == 0 {
            continue;
        }
        // For MSI: only check ports with HBA_IS bits set.
        // For wired: check all ports (the HBA_IS may not be set).
        if !check_all && (hba_is & (1 << port)) == 0 {
            continue;
        }
        let Some(_status_guard) = PORT_POLL[port].try_lock() else {
            continue;
        };
        let mut is = port_read(abar, port, PORT_IS);
        let ci_entry = port_read(abar, port, PORT_CI);
        let active_entry = PORT_ACTIVE_MASK[port].load(Ordering::Acquire) & AHCI_TRACKED_SLOT_MASK;
        trace_command_event(port, PORT_ACTIVE_CMD_NUM[port].load(Ordering::Relaxed), 0,
            EventKind::IsrEntry, ci_entry, is, 0, hba_is);
        if is == 0 && (active_entry & !ci_entry) == 0 {
            // Parallels can leave the global status latched after PORT_IS
            // clears. Acknowledge it even without a slot completion, or the
            // wired interrupt retriggers indefinitely and starves the caller.
            if (hba_is & (1 << port)) != 0 {
                ack_port_interrupt(abar, port, 0);
                AHCI_ISR_STALE_ACK[port].fetch_add(1, Ordering::Relaxed);
                // A completion can race the global W1C acknowledgement. Drain
                // fresh port status and CI before deciding there is no work,
                // just as the normal completion loop does after its ack.
                is = port_read(abar, port, PORT_IS);
                let ci_after_ack = port_read(abar, port, PORT_CI);
                let active_after_ack =
                    PORT_ACTIVE_MASK[port].load(Ordering::Acquire) & AHCI_TRACKED_SLOT_MASK;
                if is == 0 && (active_after_ack & !ci_after_ack) == 0 {
                    continue;
                }
            } else {
                continue;
            }
        }
        if is != 0 {
            AHCI_ISR_PORT_HIT[port].fetch_add(1, Ordering::Relaxed);
        }
        if port == 1 {
            AHCI_LAST_ISR_PORT1_IS.store(is, Ordering::Relaxed);
        }

        let mut loop_iterations = 0u32;
        let mut observed_is = 0;
        // Slot 0 is the only issued slot today. Defer the wake until after
        // PORT_IS has been acknowledged and the CI drain loop is stable, so the
        // woken thread cannot issue the next command while this interrupt line
        // is still asserted.
        let mut pending_cmd_num = 0u32;
        let mut pending_waiter_tid = 0u64;
        let mut is_after_clear: u32;
        let mut ci_after_clear: u32;

        // ALLOWLIST: P12-Site-7 ISR drain capped at AHCI_CI_COMPLETION_LOOP_LIMIT.
        // Linux: libahci.c::ahci_port_intr; see docs/polling-allowlist.md.
        loop {
            loop_iterations += 1;

            let ci = port_read(abar, port, PORT_CI);
            let sampled_is = is | port_read(abar, port, PORT_IS);
            observed_is |= sampled_is;
            let tfd = port_read(abar, port, PORT_TFD);
            let active_mask =
                PORT_ACTIVE_MASK[port].load(Ordering::Acquire) & AHCI_TRACKED_SLOT_MASK;
            if (active_mask & 1 != 0 || pending_cmd_num != 0)
                && (ci & 1 == 0 || sampled_is & PORT_IRQ_ENABLE != 0)
            {
                save_command_errors(port, sampled_is, tfd);
            }
            if sampled_is != 0 {
                ack_port_interrupt(abar, port, sampled_is);
            }

            let completed_slots = if slot0_can_retire(ci, observed_is, tfd) {
                detect_completed_slots(active_mask, ci, observed_is)
            } else {
                0
            };

            let mut remaining = completed_slots;
            while remaining != 0 {
                let slot = remaining.trailing_zeros() as usize;
                let slot_bit = 1u32 << slot;
                remaining &= !slot_bit;

                let was_active =
                    (PORT_ACTIVE_MASK[port].fetch_and(!slot_bit, Ordering::AcqRel) & slot_bit) != 0;
                if !was_active {
                    continue;
                }

                // The current driver issues only slot 0. The arrays are sized
                // for future multi-slot work, but only slot 0 has a command
                // token to publish back to wait_cmd_slot0().
                if slot == 0 {
                    let cmd_num = PORT_ACTIVE_CMD_NUM[port].swap(0, Ordering::AcqRel);
                    trace_retirement(port, cmd_num, slot as u8, active_mask, ci, sampled_is, loop_iterations > 1);
                    if port == 1 {
                        AHCI_LAST_ISR_PORT1_CMD_NUM.store(cmd_num, Ordering::Relaxed);
                    }
                    if cmd_num != 0 {
                        pending_cmd_num = cmd_num;
                        pending_waiter_tid = AHCI_COMPLETIONS[port][slot].waiter_tid();
                        trace_command_event(port, cmd_num, slot as u8, EventKind::ReceiptDeferred, ci, sampled_is, tfd, hba_is);
                    }
                }
            }

            is_after_clear = port_read(abar, port, PORT_IS);
            ci_after_clear = port_read(abar, port, PORT_CI);
            let active_after =
                PORT_ACTIVE_MASK[port].load(Ordering::Acquire) & AHCI_TRACKED_SLOT_MASK;
            let completed_after_clear = active_after & !ci_after_clear;

            if loop_iterations >= AHCI_CI_COMPLETION_LOOP_LIMIT {
                break;
            }
            if is_after_clear == 0 && completed_after_clear == 0 {
                break;
            }
            is = is_after_clear;
        }

        if pending_cmd_num != 0 {
            AHCI_LAST_ISR_COMPLETE_PORT.store(port as u32, Ordering::Relaxed);
            AHCI_LAST_ISR_COMPLETE_CMD.store(pending_cmd_num, Ordering::Relaxed);
            AHCI_LAST_ISR_COMPLETE_WAITER.store(pending_waiter_tid, Ordering::Relaxed);
            AHCI_COMPLETIONS[port][0].complete(pending_cmd_num);
            trace_command_event(port, pending_cmd_num, 0, EventKind::ReceiptRecorded, ci_after_clear, is_after_clear, 0, hba_is);
            AHCI_ISR_COMPLETE_HIT[port].fetch_add(1, Ordering::Relaxed);
        }
    }

    // For edge-triggered MSI: clear the SPI pending bit to re-arm.
    // For level-triggered wired: the line de-asserted when we cleared
    // PORT_IS above; the GIC handles this via EOI in exception.rs.
    #[cfg(target_arch = "aarch64")]
    if AHCI_IRQ_EDGE.load(Ordering::Relaxed) {
        gic::clear_spi_pending(irq);
    }
}

#[cfg(test)]
mod tests {
    use super::{detect_completed_slots, PORT_IRQ_COMPLETE, PORT_IRQ_D2H_REG_FIS};

    #[test]
    fn detects_completed_slots_from_ci_drop() {
        let completed = detect_completed_slots(0b0110, 0b0010, PORT_IRQ_COMPLETE);
        assert_eq!(completed, 0b0100);
    }

    #[test]
    fn falls_back_to_single_active_slot_when_ci_still_set() {
        let completed = detect_completed_slots(0b0001, 0b0001, PORT_IRQ_D2H_REG_FIS);
        assert_eq!(completed, 0b0001);
    }

    #[test]
    fn does_not_guess_when_multiple_slots_are_still_active() {
        let completed = detect_completed_slots(0b0011, 0b0011, PORT_IRQ_COMPLETE);
        assert_eq!(completed, 0);
    }
}

/// Return the GIC SPI number for the AHCI interrupt (for IRQ dispatch).
/// Returns `None` when the driver is using polling mode.
pub fn get_irq() -> Option<u32> {
    let irq = AHCI_IRQ.load(Ordering::Relaxed);
    if irq != 0 {
        Some(irq)
    } else {
        None
    }
}

/// Emit one serial attribution line after AHCI can use scheduler-sleep completions.
///
/// This is intentionally not called from the AHCI wait path or interrupt handler.
/// Boot code calls it after the scheduler has a current thread and the timer is
/// running, so the line can be parsed by multi-boot ratification harnesses without
/// perturbing command completion timing.
pub fn emit_polling_attribution_once_if_scheduler_ready() {
    let has_irq = AHCI_IRQ.load(Ordering::Relaxed) != 0;
    if !has_irq || crate::task::park::context() == crate::task::park::ParkContext::EarlyBoot {
        return;
    }

    if AHCI_POLL_ATTRIB_EMITTED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    crate::serial_println!(
        "[ahci-poll-attrib] total={} post_reg={} pre_sched={} post_sched={}",
        AHCI_POLLED_COMPLETION_COUNT.load(Ordering::Relaxed),
        AHCI_POLLED_POST_REGISTRATION_COUNT.load(Ordering::Relaxed),
        AHCI_POLLED_POST_REG_PRE_SCHEDULER.load(Ordering::Relaxed),
        AHCI_POLLED_POST_REG_SCHEDULER_RUNNING.load(Ordering::Relaxed)
    );
}

#[cfg(target_arch = "aarch64")]
pub fn last_irq_debug_snapshot() -> (u32, u32, u32, u32, u64) {
    (
        AHCI_LAST_ARMED_PORT.load(Ordering::Relaxed),
        AHCI_LAST_ARMED_CMD.load(Ordering::Relaxed),
        AHCI_LAST_ISR_COMPLETE_PORT.load(Ordering::Relaxed),
        AHCI_LAST_ISR_COMPLETE_CMD.load(Ordering::Relaxed),
        AHCI_LAST_ISR_COMPLETE_WAITER.load(Ordering::Relaxed),
    )
}

// =============================================================================
// BlockDevice Implementation
// =============================================================================

/// AHCI block device wrapping a specific port.
pub struct AhciBlockDevice {
    port_num: usize,
    dma_index: usize,
    geometry: geometry::Identify,
    stats: Option<&'static Stats>,
}

impl BlockDevice for AhciBlockDevice {
    fn is_read_only(&self) -> bool {
        !self.geometry.flush_ext
    }

    fn identity(&self) -> usize {
        // The driver has one fixed AHCI_CONTROLLER; ports are its disk coordinates.
        0x4148_0000_0000_0000 | self.port_num
    }

    fn hardware_disk(&self) -> Option<crate::block::HardwareDisk> {
        Some(crate::block::HardwareDisk::Ahci(self.port_num))
    }

    fn read_block(&self, block_num: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(block_num, 1, buf)
    }

    fn read_blocks(
        &self,
        start_block: u64,
        block_count: usize,
        buf: &mut [u8],
    ) -> Result<(), BlockError> {
        if block_count == 0 {
            return Ok(());
        }
        if start_block.checked_add(block_count as u64).is_none_or(|end| end > self.num_blocks()) {
            return Err(ReadRequest::new(self.port_num, start_block).failed(
                AhciReadError::Range, PORT_IO_OWNER[self.port_num].load(Ordering::Acquire), None));
        }
        if block_count.checked_mul(self.block_size()).is_none_or(|bytes| buf.len() < bytes) {
            return Err(ReadRequest::new(self.port_num, start_block).failed(
                AhciReadError::BufferSize, PORT_IO_OWNER[self.port_num].load(Ordering::Acquire), None));
        }

        let counted = Request::begin(self.stats, Kind::Read);
        let mut current_block = start_block;
        let mut remaining = block_count;
        let mut offset = 0usize;

        while remaining > 0 {
            let chunk = remaining.min(DMA_BUFFER_BYTES / self.block_size());
            let request = ReadRequest::new(self.port_num, current_block);

            let (port_guard, io) = begin_port_io(self.port_num, true)
                .map_err(|(error, owner)| request.failed(error, owner, None))?;
            let owner = PORT_IO_OWNER[self.port_num].load(Ordering::Relaxed);
            let setup_result = {
                let ctrl = AHCI_CONTROLLER.lock();
                if crate::task::thread::current_wait_must_unwind() {
                    Err(AhciReadError::Interrupted)
                } else {
                    ctrl.as_ref().ok_or(AhciReadError::ControllerAbsent).and_then(|ctrl| {
                        ctrl.setup_read_sectors(self.port_num, self.dma_index, current_block, chunk as u16, self.block_size(), io)
                    })
                }
            }; // AHCI_CONTROLLER lock released
            let (token, byte_count) = match setup_result {
                Ok(value) => value,
                Err(err) => {
                    let error = request.failed(err, owner, None);
                    end_port_io(self.port_num, port_guard);
                    return Err(error);
                }
            };
            drop(port_guard);

            // PHASE 2: wait (NO locks held)
            let command_token = Some(token.cmd_num);
            let wait_result = wait_cmd_slot0(token)
                .map_err(|error| request.failed(AhciReadError::Wait(error), owner, command_token));

            // PHASE 3: re-lock + finish (copy DMA result before next issue)
            let port_guard = PORT_IO_LOCK[self.port_num].lock();
            let result = wait_result.and_then(|_| {
                finish_read_sectors(
                    self.dma_index,
                    byte_count,
                    &mut buf[offset..offset + byte_count],
                )
                .map_err(|error| request.failed(AhciReadError::Finish(error), owner, command_token))
            });
            end_port_io(self.port_num, port_guard);

            result?;
            current_block += chunk as u64;
            remaining -= chunk;
            offset += byte_count;
        }

        counted.completed(offset);
        crate::task::usage::io(false, offset);
        Ok(())
    }

    fn write_block(&self, block_num: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(block_num, 1, buf)
    }

    fn write_blocks(&self, start_block: u64, block_count: usize, buf: &[u8]) -> Result<(), BlockError> {
        if block_count == 0 {
            return Ok(());
        }
        // The write fence: on a physical boot only the chosen partitions' sectors take writes.
        if self.is_read_only()
            || !crate::block::hardware_write_allowed(crate::block::HardwareDisk::Ahci(self.port_num), start_block, block_count)
        {
            return Err(BlockError::IoError);
        }
        if start_block.checked_add(block_count as u64).is_none_or(|end| end > self.num_blocks()) {
            return Err(BlockError::OutOfBounds);
        }
        let total_bytes = block_count.checked_mul(self.block_size()).ok_or(BlockError::IoError)?;
        if buf.len() < total_bytes {
            return Err(BlockError::IoError);
        }

        let counted = Request::begin(self.stats, Kind::Write);
        let mut current_block = start_block;
        let mut offset = 0usize;
        while offset < total_bytes {
            let byte_count = (total_bytes - offset).min(DMA_BUFFER_BYTES);
            let chunk = &buf[offset..offset + byte_count];

            // ── PHASE 1: lock + setup ───────────────────────────────────────
            let (port_guard, io) = begin_port_io(self.port_num, false).map_err(write_admission_error)?;
            let setup_result: Result<CmdToken, BlockError> = {
                let ctrl = AHCI_CONTROLLER.lock();
                match ctrl.as_ref() {
                    Some(ctrl) => ctrl
                        .setup_write_sectors(self.port_num, self.dma_index, current_block, chunk, self.block_size(), io)
                        .map_err(|_| BlockError::IoError),
                    None => Err(BlockError::DeviceNotReady),
                }
            }; // AHCI_CONTROLLER lock released
            let token = match setup_result {
                Ok(token) => token,
                Err(err) => {
                    end_port_io(self.port_num, port_guard);
                    return Err(err);
                }
            };
            drop(port_guard);

            // ── PHASE 2: wait (NO locks held) ────────────────────────────────
            let wait_result = wait_cmd_slot0(token).map_err(|_| BlockError::IoError);

            // ── PHASE 3: re-lock + retire ownership ──────────────────────────
            let port_guard = PORT_IO_LOCK[self.port_num].lock();
            end_port_io(self.port_num, port_guard);
            wait_result?;
            current_block += (byte_count / self.block_size()) as u64;
            offset += byte_count;
        }
        counted.completed(total_bytes);
        crate::task::usage::io(true, total_bytes);
        Ok(())
    }

    fn max_single_write_bytes(&self) -> usize {
        DMA_BUFFER_BYTES
    }

    fn block_size(&self) -> usize {
        self.geometry.logical_bytes
    }

    fn num_blocks(&self) -> u64 {
        self.geometry.sectors
    }

    fn flush(&self) -> Result<(), BlockError> {
        if self.is_read_only() { return Ok(()); }
        if crate::block::hardware_disk_read_only(crate::block::HardwareDisk::Ahci(self.port_num)) { return Ok(()); }
        let counted = Request::begin(self.stats, Kind::Flush);
        // ── PHASE 1: lock + setup ───────────────────────────────────────────
        let (port_guard, io) = begin_port_io(self.port_num, false).map_err(write_admission_error)?;
        let setup_result: Result<CmdToken, BlockError> = {
            let ctrl = AHCI_CONTROLLER.lock();
            match ctrl.as_ref() {
                Some(ctrl) => ctrl
                    .setup_flush_port(self.port_num, self.dma_index, io)
                    .map_err(|_| BlockError::IoError),
                None => Err(BlockError::DeviceNotReady),
            }
        }; // AHCI_CONTROLLER lock released
        let token = match setup_result {
            Ok(token) => token,
            Err(err) => {
                end_port_io(self.port_num, port_guard);
                return Err(err);
            }
        };
        drop(port_guard);

        // ── PHASE 2: wait (NO locks held) ────────────────────────────────────
        let wait_result = wait_cmd_slot0(token).map_err(|_| BlockError::IoError);

        // ── PHASE 3: re-lock + retire ownership ──────────────────────────────
        let port_guard = PORT_IO_LOCK[self.port_num].lock();
        end_port_io(self.port_num, port_guard);
        wait_result?;
        counted.completed(0);
        Ok(())
    }
}

// =============================================================================
// Public API
// =============================================================================

/// Initialize the AHCI driver by scanning for AHCI controllers on the PCI bus.
///
/// Returns the number of SATA devices found.
pub fn init() -> Result<usize, &'static str> {
    if AHCI_INITIALIZED.load(Ordering::Relaxed) {
        return Ok(0);
    }

    // Find AHCI controller: class=0x01 (Mass Storage), subclass=0x06 (SATA)
    let pci_devices = pci::get_devices().ok_or("PCI not enumerated")?;
    let ahci_dev = pci_devices
        .iter()
        .find(|d| d.class == pci::DeviceClass::MassStorage && d.subclass == 0x06)
        .ok_or("No AHCI controller found")?;

    crate::serial_println!(
        "[ahci] Found AHCI controller: {:04x}:{:04x} at {:02x}:{:02x}.{}",
        ahci_dev.vendor_id,
        ahci_dev.device_id,
        ahci_dev.bus,
        ahci_dev.device,
        ahci_dev.function,
    );

    let controller = AhciController::init(ahci_dev)?;
    ahci_dev.claim("ahci");
    crate::task::park::attach_completion_source(
        crate::task::park::BlockSource::Ahci,
        0,
        AHCI_IRQ.load(Ordering::Acquire) != 0,
    );

    let sata_count = controller
        .ports
        .iter()
        .flatten()
        .filter(|port| port.geometry.is_some())
        .count();

    *AHCI_CONTROLLER.lock() = Some(controller);
    AHCI_INITIALIZED.store(true, Ordering::Release);
    crate::drivers::device_class::storage_initialized("ahci", sata_device_count());
    // x86 attaches on boot_storage, after the scheduler dispatches.
    #[cfg(target_arch = "x86_64")]
    start_overdue_scan();

    #[cfg(target_arch = "x86_64")]
    for index in 0..sata_count {
        if let Some(disk) = get_block_device_by_index(index) {
            log::info!(
                "[ahci] drive identified: port {}, {} sectors of {} bytes",
                disk.port_num,
                disk.num_blocks(),
                disk.block_size()
            );
            report_first_sectors(&disk);
        }
    }

    Ok(sata_count)
}

/// After the HBA reset each implemented port renegotiates its link, and a
/// controller with staggered spin-up (CAP.SSS) holds each device unspun until
/// software sets PxCMD.SUD (AHCI 1.3.1, 10.10.1). Spin the ports up where
/// that applies, wait up to a second for their links (PxSSTS.DET = 3), then
/// give each port still without one a COMRESET (PxSCTL.DET = 1 for at least
/// a millisecond, then 0; 10.4.2) and wait up to a second again. Ports with no
/// device stay below 3, so they cost the full waits. Each implemented port's
/// SStatus is reported.
#[cfg(target_arch = "x86_64")]
fn spin_up_ports(abar: u64, cap: u32, ports_implemented: u32) {
    let ports = || (0..MAX_PORTS).filter(move |&port| ports_implemented & (1 << port) != 0);
    let linked = || {
        ports()
            .filter(|&port| port_read(abar, port, PORT_SSTS) & SSTS_DET_MASK == SSTS_DET_PRESENT)
            .fold(0u32, |mask, port| mask | 1 << port)
    };
    // P12 allowlist: bounded link-establishment wait, one second of TSC time.
    let wait_for_links = || {
        let (start, freq) = read_cntpct_and_freq();
        while linked() != ports_implemented && read_cntpct().wrapping_sub(start) < freq {
            core::hint::spin_loop();
        }
    };
    if cap & CAP_SSS != 0 {
        for port in ports() {
            let cmd = port_read(abar, port, PORT_CMD);
            port_write(abar, port, PORT_CMD, cmd | PORT_CMD_SUD | PORT_CMD_POD);
        }
    }
    wait_for_links();
    let before_reset = linked();
    if before_reset != ports_implemented {
        let unlinked = || ports().filter(move |&port| before_reset & (1 << port) == 0);
        for port in unlinked() {
            let sctl = port_read(abar, port, PORT_SCTL) & !SCTL_DET_MASK;
            port_write(abar, port, PORT_SCTL, sctl | SCTL_DET_COMRESET);
        }
        let (start, freq) = read_cntpct_and_freq();
        // P12 allowlist: COMRESET hold, two milliseconds of TSC time.
        while read_cntpct().wrapping_sub(start) < freq / 500 {
            core::hint::spin_loop();
        }
        for port in unlinked() {
            let sctl = port_read(abar, port, PORT_SCTL) & !SCTL_DET_MASK;
            port_write(abar, port, PORT_SCTL, sctl);
        }
        wait_for_links();
    }
    for port in ports() {
        crate::serial_println!(
            "[ahci] port {} link: SStatus {:#x}{}",
            port,
            port_read(abar, port, PORT_SSTS),
            if before_reset & (1 << port) != 0 { "" } else { " after COMRESET" }
        );
    }
}

/// Whether this x86 controller takes its completions by MSI: the local APIC
/// is active, the FADT allows MSI, and the function has an MSI capability.
#[cfg(target_arch = "x86_64")]
fn uses_msi(pci_dev: &pci::Device) -> bool {
    crate::arch_impl::x86_64::msi::available() && pci_dev.find_msi_capability().is_some()
}

/// The sectors the first-sectors read covers: the protective MBR, the GPT
/// header and its 32 sectors of partition entries (UEFI 2.10, 5.3).
#[cfg(target_arch = "x86_64")]
const FIRST_SECTORS: usize = 34;

/// Read a disk's first sectors once interrupts and the scheduler run, and say
/// whether the read completed by MSI and what the sectors hold. Only the kind
/// of content is reported, not its bytes.
#[cfg(target_arch = "x86_64")]
fn report_first_sectors(disk: &AhciBlockDevice) {
    let size = disk.block_size();
    let mut sectors = alloc::vec::Vec::new();
    let bytes = FIRST_SECTORS * size;
    if sectors.try_reserve_exact(bytes).is_err() {
        log::warn!("[ahci] first sectors of port {} unreadable: no memory", disk.port_num);
        return;
    }
    sectors.resize(bytes, 0);
    let completed = AHCI_ISR_COMPLETE_HIT[disk.port_num].load(Ordering::Acquire);
    let polled = AHCI_POLLED_COMPLETION_COUNT.load(Ordering::Acquire);
    if let Err(e) = disk.read_blocks(0, FIRST_SECTORS, &mut sectors) {
        log::warn!("[ahci] first sectors of port {} unreadable: {}", disk.port_num, e);
        return;
    }
    let by_msi = AHCI_IRQ_EDGE.load(Ordering::Acquire)
        && AHCI_IRQ.load(Ordering::Acquire) != 0
        && AHCI_ISR_COMPLETE_HIT[disk.port_num].load(Ordering::Acquire) != completed
        && AHCI_POLLED_COMPLETION_COUNT.load(Ordering::Acquire) == polled;
    let table = if &sectors[size..size + 8] == b"EFI PART" {
        "GPT"
    } else if sectors[510..512] == [0x55, 0xaa] {
        "MBR"
    } else {
        "none"
    };
    let record = if size == IDENTIFY_BYTES && crate::block::install::Record::parse(&sectors[..size]).is_some() {
        "present"
    } else {
        "absent"
    };
    log::info!(
        "[ahci] first sectors read by {}: port {}, LBA 0-{}; partition table {}; Breenix storage record {}",
        if by_msi { "MSI" } else { "polling" },
        disk.port_num,
        FIRST_SECTORS - 1,
        table,
        record
    );
}

/// Initialize the AHCI driver from a known platform MMIO base address.
///
/// Used on platforms like Parallels Desktop where the SATA controller
/// is an ACPI platform device at a fixed MMIO address, not a PCI device.
///
/// Returns the number of SATA devices found.
#[cfg(target_arch = "aarch64")]
pub fn init_platform(abar_phys: u64) -> Result<usize, &'static str> {
    if AHCI_INITIALIZED.load(Ordering::Relaxed) {
        return Ok(0);
    }

    let controller = AhciController::init_from_mmio(abar_phys)?;
    crate::task::park::attach_completion_source(
        crate::task::park::BlockSource::Ahci,
        0,
        AHCI_IRQ.load(Ordering::Acquire) != 0,
    );
    crate::drivers::device_class::found(
        crate::drivers::device_class::Class::Storage,
        format_args!("platform AHCI controller at {:#x}", abar_phys),
    );

    let sata_count = controller
        .ports
        .iter()
        .flatten()
        .filter(|port| port.geometry.is_some())
        .count();

    *AHCI_CONTROLLER.lock() = Some(controller);
    AHCI_INITIALIZED.store(true, Ordering::Release);
    crate::drivers::device_class::storage_initialized("ahci", sata_device_count());

    Ok(sata_count)
}

/// Get an AHCI block device for the first SATA port.
///
/// Returns None if AHCI is not initialized or no SATA devices found.
pub fn get_block_device() -> Option<AhciBlockDevice> {
    get_block_device_by_index(0)
}

/// Get the Nth AHCI SATA block device (0-indexed).
///
/// Skips non-SATA ports and ports with 0 sectors.
/// Returns None if the index is out of range.
pub fn get_block_device_by_index(index: usize) -> Option<AhciBlockDevice> {
    let ctrl = AHCI_CONTROLLER.lock();
    let ctrl = ctrl.as_ref()?;

    ctrl.ports
        .iter()
        .flatten()
        .filter_map(|port| Some(AhciBlockDevice {
            port_num: port.port_num,
            dma_index: port.dma_index,
            geometry: port.geometry?,
            stats: None,
        }))
        .nth(index)
        .map(|mut device| {
            device.stats = stats::of(device.identity(), 0);
            device
        })
}

/// Return the number of SATA block devices available.
pub fn sata_device_count() -> usize {
    let ctrl = AHCI_CONTROLLER.lock();
    match ctrl.as_ref() {
        Some(ctrl) => ctrl
            .ports
            .iter()
            .flatten()
            .filter(|port| port.geometry.is_some())
            .count(),
        None => 0,
    }
}

/// Check if AHCI is initialized.
pub fn is_initialized() -> bool {
    AHCI_INITIALIZED.load(Ordering::Acquire)
}
