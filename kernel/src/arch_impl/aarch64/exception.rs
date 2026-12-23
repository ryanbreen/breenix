//! ARM64 exception handlers.
//!
//! These handlers are called from the assembly exception vector table.
//! They process synchronous exceptions (syscalls, page faults, etc.) and IRQs.
//!
//! For syscalls (SVC from EL0), the handler delegates to the dedicated
//! syscall entry module (`syscall_entry.rs`) which provides preemption
//! handling, signal delivery, and context switch support.

#![allow(dead_code)]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch_impl::aarch64::constants;
use crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame;
use crate::arch_impl::aarch64::gic;
use crate::arch_impl::aarch64::syscall_entry::rust_syscall_handler_aarch64;
use crate::arch_impl::traits::PerCpuOps;
use crate::arch_impl::traits::SyscallFrame;
use crate::memory::address_space::Lookup;

/// Per-CPU sync exception counter: detects if a CPU is stuck in an infinite fault loop.
pub static SYNC_EXCEPTION_COUNT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// GIC INTIDs 0-1019 (SGIs, PPIs and SPIs), counted per CPU at acknowledgement
/// for /proc/stat's `intr` line and /proc/interrupts.
pub const IRQ_SOURCE_COUNT: usize = 1020;
pub static IRQ_SOURCES: crate::irq_count::IrqCounts<{ constants::MAX_CPUS }, IRQ_SOURCE_COUNT> =
    crate::irq_count::IrqCounts::new();

/// The controller and device /proc/interrupts names `source` by.
pub fn irq_source_label(source: usize) -> (&'static str, &'static str) {
    let id = source as u32;
    let kind = match source {
        0..=15 => "GIC-SGI",
        16..=31 => "GIC-PPI",
        _ => "GIC-SPI",
    };
    let block = (0..crate::drivers::virtio::block_mmio::MAX_BLOCK_DEVICES)
        .any(|index| crate::drivers::virtio::block_mmio::get_irq(index) == Some(id));
    let name = if id == constants::SGI_RESCHEDULE {
        "reschedule"
    } else if id == constants::SGI_TIMER_REARM {
        "timer-rearm"
    } else if id == constants::SGI_WAKE {
        "wake"
    } else if id == crate::arch_impl::aarch64::timer_interrupt::VIRT_TIMER_IRQ
        || id == crate::arch_impl::aarch64::timer_interrupt::PHYS_TIMER_IRQ
    {
        "timer"
    } else if id == UART0_IRQ {
        "uart"
    } else if crate::drivers::virtio::net_mmio::get_irq() == Some(id) {
        "virtio-net"
    } else if block {
        "virtio-blk"
    } else if crate::drivers::virtio::input_mmio::get_irq() == Some(id) {
        "virtio-keyboard"
    } else if crate::drivers::virtio::input_mmio::get_tablet_irq() == Some(id) {
        "virtio-tablet"
    } else if crate::drivers::virtio::sound_mmio::get_irq() == Some(id) {
        "virtio-sound"
    } else if crate::drivers::xhci::get_irq() == Some(id) {
        "xhci"
    } else if crate::gpu::irq() == Some(id) {
        "gpu"
    } else {
        ""
    };
    (kind, name)
}
/// Number of instruction aborts and PC-alignment faults taken from EL0.
pub static EL0_INSTRUCTION_FAULTS: AtomicU64 = AtomicU64::new(0);

/// CPU 0 last sync exception ESR (Exception Syndrome Register).
pub static CPU0_LAST_SYNC_ESR: AtomicU64 = AtomicU64::new(0);
/// CPU 0 last sync exception FAR (Fault Address Register).
pub static CPU0_LAST_SYNC_FAR: AtomicU64 = AtomicU64::new(0);
/// CPU 0 last sync exception ELR (Exception Link Register — faulting instruction).
pub static CPU0_LAST_SYNC_ELR: AtomicU64 = AtomicU64::new(0);
static PC_ALIGN_VERBOSE_CAPTURED: AtomicBool = AtomicBool::new(false);
static FATAL_POSTMORTEM_CAPTURED: [AtomicBool; 8] = [const { AtomicBool::new(false) }; 8];
pub(crate) fn any_fatal_postmortem_captured() -> bool {
    FATAL_POSTMORTEM_CAPTURED
        .iter()
        .any(|flag| flag.load(Ordering::Acquire))
        || EL1_FATAL_FRAME_DUMPS.load(Ordering::Acquire) != 0
}

/// EL1 fatal register dumps taken, whether or not a full postmortem followed.
///
/// WHY THIS TERM EXISTS. The self-test verdicts read
/// `any_fatal_postmortem_captured()` for their `fatal=` field, and that flag is
/// set only by `dump_fatal_postmortem_once`. A PC-alignment abort at EL1 stops
/// at `[FATAL_REGS]` without reaching it, so a leg could — and did, in the
/// saved-LR leg's own red run — print
/// `[FATAL_REGS] label=PC_ALIGN ... esr=0x8a000000` and still report
/// `fatal=0`. Every leg using that term was blind to exactly the face this
/// family is filed at. Counting the register dump closes it for all of them.
pub(crate) static EL1_FATAL_FRAME_DUMPS: AtomicU64 = AtomicU64::new(0);

/// Reader for the EL1 fatal register-dump counter.
pub fn el1_fatal_frame_dumps() -> u64 {
    EL1_FATAL_FRAME_DUMPS.load(Ordering::Acquire)
}
static FATAL_POSTMORTEM_SECTIONS_CLAIMED: [AtomicU64; 8] =
    [const { AtomicU64::new(0) }; 8];
static EL1_UNHANDLED_FAULT_LATCHED: [AtomicBool; 8] = [const { AtomicBool::new(false) }; 8];
static FATAL_POSTMORTEM_UART_LOCK: AtomicBool = AtomicBool::new(false);

struct FatalPostmortemUartGuard {
    acquired: bool,
}

impl Drop for FatalPostmortemUartGuard {
    fn drop(&mut self) {
        if self.acquired {
            FATAL_POSTMORTEM_UART_LOCK.store(false, Ordering::Release);
        }
    }
}

#[cold]
#[inline(never)]
fn acquire_fatal_postmortem_uart() -> FatalPostmortemUartGuard {
    let start: u64;
    let frequency: u64;
    unsafe {
        core::arch::asm!(
            "mrs {start}, cntvct_el0",
            "mrs {frequency}, cntfrq_el0",
            start = out(reg) start,
            frequency = out(reg) frequency,
            options(nomem, nostack, preserves_flags),
        );
    }
    let deadline = start.saturating_add(frequency / 4);

    loop {
        if FATAL_POSTMORTEM_UART_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return FatalPostmortemUartGuard { acquired: true };
        }

        let now: u64;
        unsafe {
            core::arch::asm!(
                "mrs {}, cntvct_el0",
                out(reg) now,
                options(nomem, nostack, preserves_flags),
            );
        }
        if now >= deadline {
            return FatalPostmortemUartGuard { acquired: false };
        }
        core::hint::spin_loop();
    }
}

struct El1FirstFaultEvidence {
    instruction_word: Option<u32>,
    tpidr_el1: u64,
    mpidr_el1: u64,
    sctlr_el1: u64,
    vbar_el1: u64,
    ttbr1_el1: u64,
    tcr_el1: u64,
    cntvct_el0: u64,
}

#[cold]
#[inline(never)]
fn capture_el1_first_fault_evidence(elr: u64) -> El1FirstFaultEvidence {
    extern "C" {
        static __kernel_virt_start: u8;
        static __bss_start: u8;
    }

    // The linker script does not export an __etext symbol. __bss_start is the
    // first existing upper-bound symbol after .text/.rodata/.data, so it keeps
    // the volatile read inside the mapped high-half kernel image.
    let kernel_image_text_floor = core::ptr::addr_of!(__kernel_virt_start) as u64;
    let kernel_image_upper = core::ptr::addr_of!(__bss_start) as u64;
    let instruction_word = if elr >= kernel_image_text_floor
        && elr <= kernel_image_upper.saturating_sub(core::mem::size_of::<u32>() as u64)
        && elr & 0x3 == 0
    {
        Some(unsafe { core::ptr::read_volatile(elr as *const u32) })
    } else {
        None
    };

    let tpidr_el1: u64;
    let mpidr_el1: u64;
    let sctlr_el1: u64;
    let vbar_el1: u64;
    let ttbr1_el1: u64;
    let tcr_el1: u64;
    let cntvct_el0: u64;
    unsafe {
        core::arch::asm!(
            "mrs {tpidr}, tpidr_el1",
            "mrs {mpidr}, mpidr_el1",
            "mrs {sctlr}, sctlr_el1",
            "mrs {vbar}, vbar_el1",
            "mrs {ttbr1}, ttbr1_el1",
            "mrs {tcr}, tcr_el1",
            "mrs {cntvct}, cntvct_el0",
            tpidr = out(reg) tpidr_el1,
            mpidr = out(reg) mpidr_el1,
            sctlr = out(reg) sctlr_el1,
            vbar = out(reg) vbar_el1,
            ttbr1 = out(reg) ttbr1_el1,
            tcr = out(reg) tcr_el1,
            cntvct = out(reg) cntvct_el0,
            options(nomem, nostack, preserves_flags),
        );
    }

    El1FirstFaultEvidence {
        instruction_word,
        tpidr_el1,
        mpidr_el1,
        sctlr_el1,
        vbar_el1,
        ttbr1_el1,
        tcr_el1,
        cntvct_el0,
    }
}

/// EL1 faults can interrupt code that already holds SCHEDULER. Fatal diagnostics
/// therefore consult only the per-CPU published pointer and never take that lock.
#[inline(always)]
fn current_thread_lock_free() -> Option<&'static crate::task::thread::Thread> {
    let thread_ptr =
        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::current_thread_ptr()
            as *const crate::task::thread::Thread;
    if thread_ptr.is_null() {
        None
    } else {
        Some(unsafe { &*thread_ptr })
    }
}

/// Raise fault signal `sig` with `info` for the thread whose EL0
/// instruction faulted. Returns None when the process manager is busy on
/// another CPU: the instruction is retried and faults again. Otherwise
/// returns whether a handler will run.
fn queue_el0_fault_signal(sig: u32, info: crate::signal::types::SigInfo) -> Option<bool> {
    let thread_id = crate::syscall::memory_common::get_current_thread_id()?;
    let mut guard = crate::process::try_manager()?;
    let caught = guard
        .as_mut()
        .and_then(|manager| manager.find_process_by_thread_mut(thread_id))
        .is_some_and(|(_, process)| {
            crate::signal::delivery::raise_fault_signal(process, sig, info)
        });
    Some(caught)
}

/// An EL0 fault the kernel cannot resolve: raise `sig` with `info` for the
/// faulting thread. Returns true when the exception is finished: a handler
/// runs on this exception's return, or the busy process manager leaves the
/// instruction to fault again. Returns false when the signal takes its
/// default action, which the caller carries out by ending the process with
/// status `-(sig)`.
fn raise_el0_fault_signal(
    frame: &mut Aarch64ExceptionFrame,
    sig: u32,
    info: crate::signal::types::SigInfo,
) -> bool {
    match queue_el0_fault_signal(sig, info) {
        None => true,
        Some(true) => {
            // The handler's frame is written by the return-to-user
            // continuation, in task context (E2.9).
            if crate::signal::user_work::continue_to_user_arm64(frame) == crate::signal::user_work::WorkEnd::Abandon {
                abandon_el0_return(frame);
            }
            true
        }
        Some(false) => false,
    }
}

/// The continuation found the thread must not return to EL0: it ends here,
/// and this exception returns to the idle loop, as a fault that ends its
/// process does.
fn abandon_el0_return(frame: &mut Aarch64ExceptionFrame) {
    terminate_current_scheduler_thread();
    crate::task::scheduler::set_need_resched();
    frame.elr = crate::arch_impl::aarch64::idle_loop_arm64 as *const () as u64;
    frame.spsr = 0x5; // EL1h, interrupts enabled
    set_idle_stack_for_eret();
    crate::task::scheduler::switch_to_idle();
}

/// An EL0 fault with no teardown of its own: raise `sig` with `info`, and
/// when its default action applies end the process (`end_process_for_el0_fault`)
/// with the status signal delivery gives that death.
fn take_el0_fault_signal(
    frame: &mut Aarch64ExceptionFrame,
    sig: u32,
    info: crate::signal::types::SigInfo,
) {
    if !raise_el0_fault_signal(frame, sig, info) {
        end_process_for_el0_fault(frame, crate::signal::delivery::fault_death_exit_code(sig));
    }
}

/// The signal and si_code of an EL0 data or instruction abort the kernel did
/// not resolve, from its fault status code (ESR ISS bits 0-5, DFSC/IFSC).
fn el0_abort_signal(fsc: u32) -> (u32, i32) {
    use crate::signal::constants::*;
    match fsc {
        // Translation fault: nothing is mapped there.
        0x04..=0x07 => (SIGSEGV, SEGV_MAPERR),
        0x21 => (SIGBUS, BUS_ADRALN),
        // Synchronous external abort, on the access or on a table walk, and
        // parity or ECC errors: the memory failed, not the access rights.
        0x10 | 0x13..=0x18 | 0x1B..=0x1F => (SIGBUS, BUS_OBJERR),
        // Access flag and permission faults, and the rest.
        _ => (SIGSEGV, SEGV_ACCERR),
    }
}

/// End the process of the EL0 thread whose fault signal takes its default
/// action, as the data-abort path does: the rest of its thread group dies
/// with it, its row exits and retires with `status`, and this exception
/// returns to the idle loop instead of EL0.
fn end_process_for_el0_fault(frame_ref: &mut Aarch64ExceptionFrame, status: i32) {
    crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_ENTRY_FAULT);
    let ttbr0: u64;
    unsafe {
        core::arch::asm!("mrs {}, ttbr0_el1", out(reg) ttbr0, options(nomem, nostack));
    }
    let page_table_phys = ttbr0 & !0xFFFF_0000_0000_0FFF;
    // The process exit below can retire this root. Leave it before
    // acquiring the process manager and freeing any resources.
    super::quiesce_ttbr0_for_exit();
    if let Some((pid, was_terminated)) = resolve_el0_fault_victim(page_table_phys) {
        let _ = crate::task::scheduler::with_scheduler(|sched| {
            sched.terminate_process_threads(pid.as_u64());
        });
        if !was_terminated {
            let batch = crate::task::scheduler::GroupBatchId::for_single_victim(pid.as_u64());
            crate::task::scheduler::Scheduler::send_exit_expedite_sgi(pid.as_u64(), batch);
            crate::signal::delivery::terminate_thread_group_peers(pid, status);
            crate::tracing::providers::process::trace_process_exit(
                pid.as_u64() as u16,
                status as i16 as u16,
            );
            let _ = crate::process::exit_process_and_retire(pid, status);
        }
    }
    // Mark the scheduler's thread Terminated before switch_to_idle(), so no
    // CPU dispatches it again into the retired address space.
    terminate_current_scheduler_thread();
    crate::task::scheduler::set_need_resched();
    // Set the frame before switch_to_idle(): a nested exception there must
    // already find a safe ELR/SPSR for the assembly ERET path.
    frame_ref.elr = crate::arch_impl::aarch64::idle_loop_arm64 as *const () as u64;
    frame_ref.spsr = 0x5; // EL1h, DAIF clear (interrupts enabled)
    set_idle_stack_for_eret();
    crate::task::scheduler::switch_to_idle();
}

#[cold]
#[inline(never)]
fn dump_el1_fatal_frame_and_dispatch_trace(
    label: &str,
    frame: &Aarch64ExceptionFrame,
    esr: u64,
    far: u64,
    cpu_id: usize,
) {
    let mut line = crate::serial_line::Line::new();

    EL1_FATAL_FRAME_DUMPS.fetch_add(1, Ordering::Release);
    let sp_at_crash = frame as *const _ as u64 + 272;
    line.text("\n[FATAL_REGS] label=");
    line.text(label);
    line.text(" cpu=");
    line.dec(cpu_id as u64);
    line.text(" spsr=");
    line.hex(frame.spsr);
    line.text(" esr=");
    line.hex(esr);
    line.text(" far=");
    line.hex(far);
    line.text(" elr=");
    line.hex(frame.elr);
    line.text(" sp=");
    line.hex(sp_at_crash);

    let registers = unsafe { core::slice::from_raw_parts(&frame.x0 as *const u64, 31) };
    for (register, value) in registers.iter().enumerate() {
        let separator = if register % 4 == 0 { "\n  " } else { " " };
        line.text(separator);
        line.text("x");
        line.dec(register as u64);
        line.text("=");
        line.hex(*value);
    }
    line.text("\n  DISPATCH_TRACE cpu=");
    line.dec(cpu_id as u64);
    line.text(":\n");
    crate::arch_impl::aarch64::context_switch::dump_dispatch_trace(cpu_id);
}

#[cold]
#[inline(never)]
fn dump_el1_first_fault(
    frame: &Aarch64ExceptionFrame,
    ec: u32,
    esr: u64,
    far: u64,
    cpu_id: usize,
    evidence: &El1FirstFaultEvidence,
) {
    let mut line = crate::serial_line::Line::new();

    line.text("[UNHANDLED_EC] cpu=");
    line.dec(cpu_id as u64);
    line.text(" EC=");
    line.hex(ec as u64);
    line.text(" ELR=");
    line.hex(frame.elr);
    line.text("\n[EL1_FIRST_FAULT] instruction_word=");
    if let Some(word) = evidence.instruction_word {
        line.hex32(word);
    } else {
        line.text("unavailable");
    }
    line.text(" tpidr_el1=");
    line.hex(evidence.tpidr_el1);
    line.text(" mpidr_el1=");
    line.hex(evidence.mpidr_el1);
    line.text("\n  sctlr_el1=");
    line.hex(evidence.sctlr_el1);
    line.text(" vbar_el1=");
    line.hex(evidence.vbar_el1);
    line.text(" ttbr1_el1=");
    line.hex(evidence.ttbr1_el1);
    line.text("\n  tcr_el1=");
    line.hex(evidence.tcr_el1);
    line.text(" cntvct_el0=");
    line.hex(evidence.cntvct_el0);
    line.text("\n");

    let sp_at_crash = frame as *const _ as u64 + 272;
    line.text("[FATAL_REGS] cpu=");
    line.dec(cpu_id as u64);
    line.text(" spsr=");
    line.hex(frame.spsr);
    line.text(" esr=");
    line.hex(esr);
    line.text(" far=");
    line.hex(far);
    line.text(" elr=");
    line.hex(frame.elr);
    line.text(" sp=");
    line.hex(sp_at_crash);

    let registers = unsafe { core::slice::from_raw_parts(&frame.x0 as *const u64, 31) };
    for (register, value) in registers.iter().enumerate() {
        let separator = if register % 4 == 0 { "\n  " } else { " " };
        line.text(separator);
        line.text("x");
        line.dec(register as u64);
        line.text("=");
        line.hex(*value);
    }
    line.text("\n");

    crate::arch_impl::aarch64::context_switch::dump_dispatch_trace(cpu_id);

    crate::arch_impl::aarch64::context_switch::dump_all_save_skew_snapshots();
    crate::task::scheduler::dump_cpu_state_history_postmortem(cpu_id);
    crate::arch_impl::aarch64::context_switch::dump_all_dispatch_mismatch_snapshots();
    crate::arch_impl::aarch64::context_switch::dump_all_eret_frame_anomaly_snapshots();
    crate::arch_impl::aarch64::context_switch::dump_all_inline_save_skew_snapshots();
    dump_fatal_postmortem_once("UNHANDLED_EC");
}

#[cold]
#[inline(never)]
fn handle_unhandled_el1_exception(frame: &Aarch64ExceptionFrame, ec: u32, esr: u64, far: u64) -> ! {
    unsafe {
        core::arch::asm!("msr daifset, #0xf", options(nomem, nostack));
    }
    super::irq_mask_account::opened();

    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    let first_fault = cpu_id < EL1_UNHANDLED_FAULT_LATCHED.len()
        && EL1_UNHANDLED_FAULT_LATCHED[cpu_id]
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
    if first_fault {
        let evidence = capture_el1_first_fault_evidence(frame.elr);
        let fatal_uart_guard = acquire_fatal_postmortem_uart();
        dump_el1_first_fault(frame, ec, esr, far, cpu_id, &evidence);
        drop(fatal_uart_guard);
        crate::graphics::boot_screen::show_fault(esr, far, frame.elr);
    }

    loop {
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }
}

/// Set the per-CPU idle/boot stack in `user_rsp_scratch` so the assembly ERET
/// path restores SP to a safe stack when redirecting to idle_loop_arm64.
///
/// CRITICAL: Always use the CPU's boot stack (computed from CPU ID), NOT
/// `Aarch64PerCpu::kernel_stack_top()`. The per-CPU kernel_stack_top holds
/// the LAST DISPATCHED thread's kernel stack — when called from an exception
/// handler after a user process crash, this would be the crashed process's
/// kernel stack, causing the idle thread to run on a stack that may be freed
/// during process cleanup.
#[inline(always)]
pub(crate) fn set_idle_stack_for_eret() {
    use crate::arch_impl::aarch64::percpu::Aarch64PerCpu;

    let cpu_id = Aarch64PerCpu::cpu_id() as usize;
    let idle_stack = super::constants::percpu_kernel_stack_top(cpu_id);
    crate::gpu::panic::abandon_accesses();
    unsafe {
        Aarch64PerCpu::set_user_rsp_scratch(idle_stack);
        Aarch64PerCpu::set_kernel_stack_top(idle_stack);
        let kernel_ttbr0 = super::kernel_ttbr0();
        Aarch64PerCpu::set_next_cr3(kernel_ttbr0);
        Aarch64PerCpu::set_saved_process_cr3(0);
        Aarch64PerCpu::set_current_thread_ptr(core::ptr::null_mut());
        Aarch64PerCpu::clear_preempt_active();
    }
}

/// Mark the current thread as Terminated in the scheduler and remove from ready queue.
///
/// Called from exception handlers after `pm.exit_process()` to prevent the
/// scheduler from re-dispatching a thread whose process has been terminated
/// (page tables freed, FDs closed, etc.). Without this, other CPUs can pick
/// up the "still Ready" thread and ERET into a freed address space.
///
/// Must be called BEFORE `switch_to_idle()`, because after that call
/// `current_thread_id()` returns the idle thread ID.
fn terminate_current_scheduler_thread() {
    if let Some(thread_id) = crate::task::scheduler::current_thread_id() {
        crate::task::scheduler::with_scheduler(|sched| {
            if let Some(thread) = sched.get_thread_mut(thread_id) {
                // It runs on this CPU: keep the time it ran up to its death.
                thread.charge_cpu_if_running(crate::time::get_cpu_ticks());
                thread.set_terminated();
            }
            sched.remove_from_ready_queue(thread_id);
        });
    }
}

fn defer_current_user_thread_sigsegv_exit(
    label: &str,
    frame_addr: u64,
    entry_already_counted: bool,
) {
    // Publish the deferred exit only after this CPU has left the retiring root
    // and cleared both assembly return shadows. A peer CPU may drain the queue
    // immediately after publication.
    super::quiesce_ttbr0_for_exit();

    let stack_owner =
        crate::arch_impl::aarch64::context_switch::last_dispatched_tid_for_stack_address(
            frame_addr,
        )
        .and_then(|(_, tid)| (tid != 0).then_some(tid));
    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    let victim_tid = stack_owner
        .or_else(|| crate::arch_impl::aarch64::context_switch::last_dispatched_tid(cpu_id));

    if let Some(tid) = victim_tid {
        let mut line = crate::serial_line::Line::new();
        if !entry_already_counted {
            crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_ENTRY_FAULT);
        }
        let queued = crate::task::process_task::defer_fault_sigsegv_exit(tid);
        line.text(label);
        line.text(" deferred_tid=");
        line.dec(tid);
        line.text(" queued=");
        line.dec(if queued { 1 } else { 0 });
        line.text("\n");
    } else {
        let mut line = crate::serial_line::Line::new();
        line.text(label);
        line.text(" deferred_tid=none\n");
    }
}

/// Resolve an EL0 fault victim and record whether the CR3 and dispatched-TID
/// evidence agree. The dispatched TID is read from the existing lock-free
/// per-CPU dispatch record so this exception path never acquires SCHEDULER.
fn resolve_el0_fault_victim(page_table_phys: u64) -> Option<(crate::process::ProcessId, bool)> {
    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    let dispatched_tid =
        crate::arch_impl::aarch64::context_switch::last_dispatched_tid(cpu_id);
    let resolution = crate::process::with_process_manager(|pm| {
        // The faulting thread's own row, when it runs on the faulting address
        // space: a CLONE_VM thread's row does not own the table, so the table
        // owner is another row of its group, which did not fault.
        let tid_owner = dispatched_tid.and_then(|tid| {
            pm.find_process_by_thread(tid).map(|(pid, process)| {
                let runs_here = process.cr3_value() == Some(page_table_phys);
                (pid, process.is_terminated(), runs_here)
            })
        });
        // The row on the faulting address space: a CLONE_VM sibling's when
        // the faulting thread's own row has left it.
        let cr3_victim = pm
            .iter_processes()
            .find(|(_, process)| !process.is_tombstone() && process.cr3_value() == Some(page_table_phys))
            .map(|(pid, process)| (pid, process.is_terminated()));
        (tid_owner, cr3_victim)
    });

    let (tid_owner, cr3_victim) = resolution.unwrap_or((None, None));
    if cr3_victim.is_none() {
        crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_CR3_MISS);
    }

    match (tid_owner, cr3_victim) {
        // The faulting thread's row dies: its exit kills the rest of the
        // group, and the group's address space goes with its last row.
        (Some((tid_pid, tid_terminated, true)), Some(_)) => Some((tid_pid, tid_terminated)),
        (Some((tid_pid, _, false)), Some((cr3_pid, was_terminated))) => {
            if tid_pid != cr3_pid {
                crate::trace_count!(
                    crate::tracing::providers::teardown::TEARDOWN_VICTIM_DIVERGENCE
                );
            }
            Some((cr3_pid, was_terminated))
        }
        (None, Some(victim)) => Some(victim),
        (Some(_), None) => None,
        (None, None) => {
            crate::trace_count!(
                crate::tracing::providers::teardown::EXIT_ATTRIBUTION_UNCERTAIN
            );
            None
        }
    }
}

#[cold]
#[inline(never)]
fn dump_fatal_postmortem_section<F>(cpu_id: usize, section: usize, heading: &str, dump: F)
where
    F: FnOnce(),
{
    let mut line = crate::serial_line::Line::new();
    let section_bit = 1u64 << section;
    if FATAL_POSTMORTEM_SECTIONS_CLAIMED[cpu_id].fetch_or(section_bit, Ordering::AcqRel)
        & section_bit
        != 0
    {
        return;
    }

    line.text(heading);
    dump();
}

fn dump_fatal_postmortem_once(label: &str) {
    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    if cpu_id >= FATAL_POSTMORTEM_CAPTURED.len() {
        return;
    }

    if !FATAL_POSTMORTEM_CAPTURED[cpu_id].swap(true, Ordering::AcqRel) {
        let mut line = crate::serial_line::Line::new();
        line.text("[FATAL_POSTMORTEM] cpu=");
        line.dec(cpu_id as u64);
        line.text(" label=");
        line.text(label);
    }

    // Claim each section before entering it. If the section itself faults, a
    // nested postmortem skips that in-progress section and continues with the
    // remaining evidence instead of losing the rest of the dump.
    dump_fatal_postmortem_section(cpu_id, 0, "\n  Deferred requeue snapshots:\n", || {
        crate::arch_impl::aarch64::context_switch::dump_defer_requeue_snapshots();
    });
    dump_fatal_postmortem_section(cpu_id, 1, "\n  Idle redirect histories:\n", || {
        crate::arch_impl::aarch64::context_switch::dump_all_idle_redirect_histories();
    });
    dump_fatal_postmortem_section(cpu_id, 2, "\n  Stack pivot alias histories:\n", || {
        crate::arch_impl::aarch64::context_switch::dump_stack_pivot_alias_history();
    });
    dump_fatal_postmortem_section(cpu_id, 3, "\n  Save-skew slots:\n", || {
        crate::arch_impl::aarch64::context_switch::dump_all_save_skew_snapshots();
    });
    dump_fatal_postmortem_section(cpu_id, 4, "\n  Inline save-skew slots:\n", || {
        crate::arch_impl::aarch64::context_switch::dump_all_inline_save_skew_snapshots();
    });
    dump_fatal_postmortem_section(cpu_id, 5, "\n  Stack-half boundary canaries:\n", || {
        let mut line = crate::serial_line::Line::new();
        for canary_cpu in 0..super::constants::MAX_CPUS {
            line.text("    cpu=");
            line.dec(canary_cpu as u64);
            line.text(" intact=");
            line.dec(super::constants::percpu_stack_boundary_canary_is_intact(canary_cpu) as u64);
            // The record's own sentinel, reported separately: a downward
            // overrun destroys it BEFORE it can reach the ownership record, so
            // a 0 here with a 1 above is the reading that says the record the
            // custody predicate would have consulted is stack bytes.
            line.text(" record_guard=");
            line.dec(super::constants::percpu_stack_overrun_sentinel_is_intact(canary_cpu) as u64);
            line.text("\n");
        }
        // The refusal TOTAL, which the per-record emissions stop reporting once
        // the whole-boot budget is spent. Without this the counter has no
        // reader and 17 refusals look exactly like 16.
        line.text("    percpu_stack_alien_refusals=");
        line.dec(crate::arch_impl::aarch64::percpu::percpu_stack_alien_refusals());
        // Steals the selection side declined for the same custody rule. A
        // refusal count of 0 next to a non-zero routed count is the reading
        // that says the pinning worked: the thread was kept off the wrong CPU
        // instead of being refused after it got there.
        line.text(" percpu_stack_selection_routed=");
        line.dec(crate::task::scheduler::percpu_stack_selection_routed());
        line.text("\n");
        // Saved-LR report totals. Same argument as the line above: the
        // per-record emissions stop at their whole-boot budget, so without a
        // total here 9 non-PC words and 8 read identically.
        let (lr_nontext, lr_tid, lr_value, lr_sites, lr_el0_kernel) =
            crate::arch_impl::aarch64::context_switch::saved_lr_report_snapshot();
        line.text("    saved_lr_nontext=");
        line.dec(lr_nontext);
        line.text(" last_tid=");
        line.dec(lr_tid);
        line.text(" last_lr=");
        line.hex(lr_value);
        line.text(" sites=");
        line.hex(lr_sites);
        line.text(" el0_kernel_lr=");
        line.dec(lr_el0_kernel);
        line.text("\n");
        line.text("    ret_stage_refusals=");
        line.dec(
            crate::arch_impl::aarch64::context_switch::RET_STAGE_REFUSALS
                .load(core::sync::atomic::Ordering::Acquire),
        );
        line.text("\n");
    });
    dump_fatal_postmortem_section(cpu_id, 6, "\n  Last-dispatched tids:\n", || {
        crate::arch_impl::aarch64::context_switch::dump_all_last_dispatched_tids();
        crate::arch_impl::aarch64::context_switch::dump_all_eret_guard_records();
        crate::arch_impl::aarch64::context_switch::emit_resume_pc_census();
    });
    // Section 7 is failure-capture PR-4's terminal edge on this architecture.
    //
    // The `[BXCAP]` record goes FIRST inside the section: it is bounded, it
    // brackets itself with `BEGIN`/`END`, and a reader (or a gate's drain,
    // PR-5) can tell a complete capture from a cut-off one. The unbounded
    // `dump_all_buffers()` follows it, unchanged.
    //
    // KEPT RATHER THAN REPLACED, a deliberate departure from the plan's
    // section 6. `[BXCAP:EV]` emits at most 32 events from the CAPTURING
    // CPU's ring (kernel/src/capture/sections.rs); `dump_all_buffers()`
    // emits up to 1024 from each of 8. Replacing the second with the first
    // would narrow the evidence on the one path in this tree that already
    // has the wide version, which is the opposite of what this program is
    // for. The round doc records the departure and its reason.
    //
    // The two words are ESR_EL1 and FAR_EL1, read here rather than passed
    // down: this runs inside the exception handler, and two `mrs` reads add
    // no lock, no allocation and no serial byte to a path that may not have
    // any of them.
    //
    // CAVEAT this inherits from the section-skip design above: if a fault is
    // taken while sections 0-6 are running (the label printed at the top of
    // this postmortem is for that ORIGINAL fault), the ORIGINAL invocation
    // abandons this section and a NESTED invocation is the one that reaches
    // section 7. In that case these `mrs` reads describe the NESTED fault,
    // not the one named by the printed label -- the record's a0/a1 are the
    // most recent EL1 fault on this CPU at the point section 7 runs, which
    // is not provably the labeled one.
    dump_fatal_postmortem_section(cpu_id, 7, "\n  Trace buffers:\n", || {
        let esr: u64;
        let far: u64;
        unsafe {
            core::arch::asm!(
                "mrs {esr}, esr_el1",
                "mrs {far}, far_el1",
                esr = out(reg) esr,
                far = out(reg) far,
                options(nomem, nostack, preserves_flags),
            );
        }
        crate::capture::emit(crate::capture::Edge::Fault, esr, far);
        crate::tracing::dump_all_buffers();
    });
}

/// Write one complete `  STACK=` row naming the stack region `frame_addr` is on.
#[inline(never)]
fn dump_stack_classification(frame_addr: u64) {
    let stack_base = super::constants::percpu_stack_region_base();
    let stack_end = stack_base + super::constants::PERCPU_STACK_REGION_SIZE as u64;
    if frame_addr >= stack_base && frame_addr < stack_end {
        let mut line = crate::serial_line::Line::new();
        let offset_from_base = frame_addr - stack_base;
        let cpu_id = offset_from_base / super::constants::PERCPU_STACK_STRIDE;
        let offset_in_slot = offset_from_base % super::constants::PERCPU_STACK_STRIDE;
        if offset_in_slot < super::constants::PERCPU_SCHED_STACK_SIZE {
            line.text("  STACK=sched_cpu");
        } else {
            line.text("  STACK=boot_cpu");
        }
        line.dec(cpu_id);
        line.text("\n");
    } else if crate::memory::kernel_stack::is_kernel_stack_va(frame_addr) {
        let mut line = crate::serial_line::Line::new();
        line.text("  STACK=alloc_kstack");
        if let Some((slot, tid)) =
            crate::arch_impl::aarch64::context_switch::last_dispatched_tid_for_stack_address(
                frame_addr,
            )
        {
            line.text(" slot=");
            line.dec(slot as u64);
            line.text(" last_dispatched_tid=");
            line.dec(tid);
        }
        line.text("\n");
    } else {
        let mut line = crate::serial_line::Line::new();
        line.text("  STACK=unknown\n");
    }
}

/// ARM64 syscall result type (mirrors x86_64 version)
#[derive(Debug)]
pub enum SyscallResult {
    Ok(u64),
    Err(u64),
}

/// Exception Syndrome Register (ESR_EL1) exception class values
mod exception_class {
    pub const UNKNOWN: u32 = 0b000000;
    pub const SVC_AARCH64: u32 = 0b010101; // SVC instruction (syscall)
    pub const SYSTEM_REGISTER: u32 = 0b011000; // Trapped MSR, MRS or system instruction
    pub const INSTRUCTION_ABORT_LOWER: u32 = 0b100000;
    pub const INSTRUCTION_ABORT_SAME: u32 = 0b100001;
    pub const DATA_ABORT_LOWER: u32 = 0b100100;
    pub const DATA_ABORT_SAME: u32 = 0b100101;
    pub const SP_ALIGNMENT: u32 = 0b100110;
    pub const MEMORY_COPY_SET: u32 = 0b100111; // FEAT_MOPS Memory Copy/Set exception
    pub const FP_EXCEPTION: u32 = 0b101100;
    pub const SERROR: u32 = 0b101111;
    pub const BREAKPOINT_LOWER: u32 = 0b110000;
    pub const BREAKPOINT_SAME: u32 = 0b110001;
    pub const SOFTWARE_STEP_LOWER: u32 = 0b110010;
    pub const SOFTWARE_STEP_SAME: u32 = 0b110011;
    pub const WATCHPOINT_LOWER: u32 = 0b110100;
    pub const WATCHPOINT_SAME: u32 = 0b110101;
    pub const BRK_AARCH64: u32 = 0b111100; // BRK instruction
}

/// Only a user-address fault during a user thread's syscall can abandon that
/// task. IRQ/softirq faults and kernel-address faults belong to the kernel.
fn route_el1_abort(esr: u64, far: u64, elr: u64) {
    let recoverable = !crate::per_cpu_aarch64::in_interrupt()
        && far < crate::memory::layout::USER_STACK_REGION_END
        && current_thread_lock_free().is_some_and(|thread| {
            thread.privilege == crate::task::thread::ThreadPrivilege::User
                && thread.signals.in_syscall.load(Ordering::Acquire)
        });
    if recoverable {
        crate::graphics::boot_screen::show_recoverable_fault(esr, far, elr);
    } else {
        crate::graphics::boot_screen::show_fault(esr, far, elr);
        // Park rather than abandoning the active IRQ frame or signaling its task.
        if crate::per_cpu_aarch64::in_interrupt() {
            crate::gpu::panic::park();
        }
    }
}

/// Handle synchronous exceptions (syscalls, page faults, etc.)
///
/// Called from assembly with:
/// - x0 = pointer to Aarch64ExceptionFrame
/// - x1 = ESR_EL1 (Exception Syndrome Register)
/// - x2 = FAR_EL1 (Fault Address Register)
#[no_mangle]
pub extern "C" fn handle_sync_exception(frame: *mut Aarch64ExceptionFrame, esr: u64, far: u64) {
    // The CPU takes the exception masked; the return restores the frame's
    // DAIF.
    let _masked = super::irq_mask_account::ExceptionStretch::begin(frame);
    // Per-CPU sync exception counter — increment FIRST, before any branching.
    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    if cpu_id < 8 {
        SYNC_EXCEPTION_COUNT[cpu_id].fetch_add(1, Ordering::Relaxed);
    }
    // A fault taken from EL0, a page fault say, is system time until the
    // exception returns to EL0.
    let _user_time = KernelTime::enter(frame);
    // CPU 0: capture last ESR, FAR, and ELR for post-mortem diagnosis.
    if cpu_id == 0 {
        CPU0_LAST_SYNC_ESR.store(esr, Ordering::Relaxed);
        CPU0_LAST_SYNC_FAR.store(far, Ordering::Relaxed);
        let elr: u64;
        unsafe {
            core::arch::asm!("mrs {}, elr_el1", out(reg) elr, options(nomem, nostack));
        }
        CPU0_LAST_SYNC_ELR.store(elr, Ordering::Relaxed);
    }

    let ec = ((esr >> 26) & 0x3F) as u32; // Exception Class
    let iss = (esr & 0x1FFFFFF) as u32; // Instruction Specific Syndrome

    match ec {
        exception_class::SVC_AARCH64 => {
            // Syscall - ARM64 ABI: X8=syscall number, X0-X5=args, X0=return
            // Delegate to the dedicated syscall entry module which handles:
            // - Preemption counting
            // - EL0_CONFIRMED marker
            // - Signal delivery on return
            // - Context switch checking
            let frame = unsafe { &mut *frame };

            // Check if from EL0 (userspace) - use full handler with preemption/signals
            let from_el0 = (frame.spsr & 0xF) == 0;
            if from_el0 {
                rust_syscall_handler_aarch64(frame);
            } else {
                // From EL1 (kernel) - use simple handler (shouldn't happen normally)
                handle_syscall(frame);
            }
        }

        exception_class::DATA_ABORT_LOWER | exception_class::DATA_ABORT_SAME => {
            // Fast path: if an MMIO probe is in progress, record the fault and
            // advance ELR past the faulting instruction.  This allows
            // probe_mmio_u32() in gic.rs to detect non-responding hardware
            // without crashing the kernel.
            //
            // DFSC=0x10 is "Synchronous External Abort" (non-responding device).
            // We also catch DFSC=0x00 (Address size fault, level 0) and similar
            // translation faults that may fire when the MMIO VA is not mapped,
            // though on ARM64 with a fixed 1:1 HHDM the MMIO VA should be mapped.
            {
                use crate::arch_impl::aarch64::gic::{MMIO_PROBE_ACTIVE, MMIO_PROBE_FAULTED};
                if MMIO_PROBE_ACTIVE.load(core::sync::atomic::Ordering::SeqCst) {
                    MMIO_PROBE_ACTIVE.store(false, core::sync::atomic::Ordering::SeqCst);
                    MMIO_PROBE_FAULTED.store(true, core::sync::atomic::Ordering::SeqCst);
                    // Advance ELR past the faulting load instruction (always 4 bytes on ARM64).
                    let frame_ref = unsafe { &mut *frame };
                    frame_ref.elr += 4;
                    #[cfg(all(
                        target_arch = "aarch64",
                        any(
                            feature = "resume_pc_el1_oracle",
                            feature = "eret_zero_pc_oracle",
                            all(
                                feature = "resume_pc_el0_frame_oracle",
                                any(
                                    feature = "resume_pc_el0_kernel_oracle",
                                    feature = "resume_pc_el0_tid_oracle"
                                )
                            )
                        )
                    ))]
                    crate::task::ret_zero_pc_oracle::inject_el1_frame_resume_pc_if_armed(
                        frame_ref,
                    );
                    return;
                }
            }

            // The profiler's fault accounting, to this arm's end.
            #[cfg(feature = "profile")]
            let _profile_fault = crate::profile::FaultScope::enter();

            // The fault's regime (E2.9, `memory::fault::Regime`): an EL0
            // fault, or the user-copy routine's, taken with IRQs unmasked
            // may sleep and restart; it is released before any signal is
            // raised, and on each return below.
            let regime = {
                // SAFETY: the assembly entry passes the frame it just saved.
                let saved = unsafe { &*frame };
                let el0 = (saved.spsr & 0xF) == 0;
                let uaccess = !el0 && crate::syscall::userptr::uaccess_fixup(saved.elr, far).is_some();
                let unmasked = saved.spsr & (1 << 7) == 0;
                crate::memory::fault::Regime::enter(el0, (el0 || uaccess) && unmasked, false)
            };

            // Try to handle as CoW fault first
            if handle_cow_fault_arm64(far, iss, ec == exception_class::DATA_ABORT_LOWER, &regime) {
                #[cfg(feature = "profile")]
                crate::profile::fault_kind(crate::profile::FAULT_COW);
                // CoW fault handled successfully, return to userspace
                #[cfg(all(
                    target_arch = "aarch64",
                    any(
                        feature = "resume_pc_el1_oracle",
                        feature = "eret_zero_pc_oracle",
                        all(
                            feature = "resume_pc_el0_frame_oracle",
                            any(
                                feature = "resume_pc_el0_kernel_oracle",
                                feature = "resume_pc_el0_tid_oracle"
                            )
                        )
                    )
                ))]
                crate::task::ret_zero_pc_oracle::inject_el1_frame_resume_pc_if_armed(unsafe {
                    &mut *frame
                });
                return;
            }

            // Not a CoW fault or couldn't be handled
            let frame_ref = unsafe { &mut *frame };
            let dfsc = (iss & 0x3F) as u16;

            // Check if from userspace (EL0) - SPSR[3:0] indicates source EL
            let from_el0 = (frame_ref.spsr & 0xF) == 0;

            // An access below the user stack, from EL0 or from the user-copy
            // routine on a syscall's buffer, grows the stack and is retried.
            if (from_el0 || crate::syscall::userptr::uaccess_fixup(frame_ref.elr, far).is_some())
                && handle_stack_growth_arm64(far, iss, from_el0, &regime)
            {
                #[cfg(feature = "profile")]
                crate::profile::fault_kind(crate::profile::FAULT_ANON);
                return;
            }

            // A private file mapping: an EL0 access, or a kernel access to a
            // user address (the user-copy routine or a raw user pointer), is
            // resolved from the file's page cache and retried. An EL0 access
            // that cannot complete raises SIGSEGV/SIGBUS through the process's
            // signal dispositions and is retried until the signal is taken.
            if from_el0 || far < crate::memory::layout::USER_STACK_REGION_END {
                let access = if (iss >> 6) & 1 == 1 {
                    crate::memory::file_map::Access::Write
                } else {
                    crate::memory::file_map::Access::Read
                };
                match file_mapping_fault(far, iss, access, from_el0, &regime).delivered() {
                    crate::memory::file_map::FaultOutcome::NotFile => {}
                    crate::memory::file_map::FaultOutcome::Signal(sig) => {
                        // Raised for the thread: its handler runs on this
                        // return, or its default action ends the process.
                        if from_el0 {
                            drop(regime);
                            take_el0_fault_signal(frame_ref, sig, crate::memory::anon_map::fault_info(sig, far));
                            return;
                        }
                    }
                    _ => return,
                }
            }

            // A page another CPU was remapping under the process manager when
            // this EL0 access found it: retried once the change is complete.
            if from_el0 && el0_fault_raced_mapping(far, iss, &regime) {
                return;
            }
            drop(regime);

            // A kernel fault on a user address at one of the user-copy
            // routine's unprivileged accesses is the syscall's bad pointer,
            // not a kernel bug: resume at the routine's fault exit, which
            // returns EFAULT to the syscall.
            if !from_el0 {
                if let Some(fixup) = crate::syscall::userptr::uaccess_fixup(frame_ref.elr, far) {
                    frame_ref.elr = fixup;
                    return;
                }
            }

            // Anything else from EL0 raises SIGSEGV, or SIGBUS for a
            // misaligned access or a hardware error, for the thread's
            // handler; the default action ends the process below.
            let (el0_sig, el0_code) = el0_abort_signal(dfsc as u32);
            if from_el0 {
                let info = crate::signal::types::SigInfo::fault(el0_code, far).from_trap(0, esr);
                if raise_el0_fault_signal(frame_ref, el0_sig, info) {
                    return;
                }
            }
            let el0_status = crate::signal::delivery::fault_death_exit_code(el0_sig);
            let fatal_uart_guard = if from_el0 {
                None
            } else {
                Some(acquire_fatal_postmortem_uart())
            };
            let ttbr0: u64;
            unsafe {
                core::arch::asm!("mrs {}, ttbr0_el1", out(reg) ttbr0, options(nomem, nostack));
            }

            // Lock-free trace: data abort event
            crate::tracing::providers::process::trace_data_abort(0, dfsc);

            // Lock-free diagnostic — serial_println! acquires SERIAL lock which
            // can deadlock on SMP if another CPU holds SCHEDULER.
            {
                let mut line = crate::serial_line::Line::new();

                line.text("\n[DATA_ABORT] FAR=");
                line.hex(far);
                line.text(" ELR=");
                line.hex(frame_ref.elr);
                line.text(" ESR=");
                line.hex(esr);
                line.text(" DFSC=");
                line.hex(dfsc as u64);
                line.text(" TTBR0=");
                line.hex(ttbr0);
                line.text(" from_el0=");
                line.char(if from_el0 { b'1' } else { b'0' });
                line.text("\n");

                // For kernel-mode faults, dump extra diagnostic info to identify
                // the faulting code path (null deref, wild pointer, use-after-free)
                if !from_el0 {
                    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id();
                    dump_el1_fatal_frame_and_dispatch_trace(
                        "DATA_ABORT",
                        frame_ref,
                        esr,
                        far,
                        cpu_id as usize,
                    );
                    line.text("  cpu=");
                    line.dec(cpu_id as u64);
                    line.text("\n  x19=");
                    line.hex(frame_ref.x19);
                    line.text(" x20=");
                    line.hex(frame_ref.x20);
                    line.text(" x8=");
                    line.hex(frame_ref.x8);
                    line.text(" x9=");
                    line.hex(frame_ref.x9);
                    line.text(" x29=");
                    line.hex(frame_ref.x29);
                    line.text(" x30=");
                    line.hex(frame_ref.x30);
                    // SP at crash = frame address + 272 (exception frame size)
                    line.text(" sp=");
                    line.hex(frame as u64 + 272);
                    let current_thread = current_thread_lock_free();
                    if let Some(thread) = current_thread {
                        let tid = thread.id();
                        line.text(" tid=");
                        line.dec(tid);
                        line.text(" name=");
                        line.text(&thread.name);
                    }

                    // Per-CPU state diagnostic: shows whether kernel_stack_top and
                    // user_rsp_scratch are correct for the current thread.
                    let percpu_kst =
                        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::kernel_stack_top();
                    line.text("\n  percpu_kst=");
                    line.hex(percpu_kst);
                    let user_rsp: u64;
                    unsafe {
                        let percpu_base: u64;
                        core::arch::asm!("mrs {}, tpidr_el1", out(reg) percpu_base, options(nomem, nostack));
                        user_rsp = if percpu_base != 0 {
                            core::ptr::read_volatile((percpu_base + 40) as *const u64)
                        } else {
                            0
                        };
                    }
                    line.text(" user_rsp_scratch=");
                    line.hex(user_rsp);

                    // Check thread's expected kernel_stack_top from scheduler
                    if let Some(thread) = current_thread {
                        let thread_kst = thread
                            .kernel_stack_top
                            .map(|value| value.as_u64())
                            .unwrap_or(0);
                        line.text(" thread_kst=");
                        line.hex(thread_kst);
                    }

                    let (armed_port, armed_cmd, isr_port, isr_cmd, waiter_tid) =
                        crate::drivers::ahci::last_irq_debug_snapshot();
                    line.text("\n  AHCI arm port=");
                    line.dec(armed_port as u64);
                    line.text(" cmd=");
                    line.dec(armed_cmd as u64);
                    line.text(" isr port=");
                    line.dec(isr_port as u64);
                    line.text(" cmd=");
                    line.dec(isr_cmd as u64);
                    line.text(" waiter_tid=");
                    line.dec(waiter_tid);
                    line.text("\n");

                    // Classify which stack region the frame is on
                    let frame_addr = frame as u64;
                    dump_stack_classification(frame_addr);
                }
            }

            if from_el0 {
                crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_ENTRY_FAULT);
                // Page table walk diagnostic: dump L0-L3 entries for the fault VA
                // to understand why the mapping is missing or has wrong permissions.
                {
                    let mut line = crate::serial_line::Line::new();

                    let pt_base = ttbr0 & 0x0000_FFFF_FFFF_F000;
                    let hhdm: u64 = 0xFFFF_0000_0000_0000;
                    line.text("\n[PT_WALK] VA=");
                    line.hex(far);
                    line.text(" TTBR0_phys=");
                    line.hex(pt_base);

                    // L0 index: bits [47:39]
                    let l0_idx = ((far >> 39) & 0x1FF) as usize;
                    let l0_table = (hhdm + pt_base) as *const u64;
                    let l0_entry = unsafe { core::ptr::read_volatile(l0_table.add(l0_idx)) };
                    line.text(" L0[");
                    line.hex(l0_idx as u64);
                    line.text("]=");
                    line.hex(l0_entry);

                    if l0_entry & 0x3 == 0x3 {
                        // Valid table descriptor -> walk L1
                        let l1_base = l0_entry & 0x0000_FFFF_FFFF_F000;
                        let l1_idx = ((far >> 30) & 0x1FF) as usize;
                        let l1_table = (hhdm + l1_base) as *const u64;
                        let l1_entry = unsafe { core::ptr::read_volatile(l1_table.add(l1_idx)) };
                        line.text(" L1[");
                        line.hex(l1_idx as u64);
                        line.text("]=");
                        line.hex(l1_entry);

                        if l1_entry & 0x3 == 0x3 {
                            // Valid table descriptor -> walk L2
                            let l2_base = l1_entry & 0x0000_FFFF_FFFF_F000;
                            let l2_idx = ((far >> 21) & 0x1FF) as usize;
                            let l2_table = (hhdm + l2_base) as *const u64;
                            let l2_entry =
                                unsafe { core::ptr::read_volatile(l2_table.add(l2_idx)) };
                            line.text(" L2[");
                            line.hex(l2_idx as u64);
                            line.text("]=");
                            line.hex(l2_entry);

                            if l2_entry & 0x3 == 0x3 {
                                // Valid table descriptor -> walk L3
                                let l3_base = l2_entry & 0x0000_FFFF_FFFF_F000;
                                let l3_idx = ((far >> 12) & 0x1FF) as usize;
                                let l3_table = (hhdm + l3_base) as *const u64;
                                let l3_entry =
                                    unsafe { core::ptr::read_volatile(l3_table.add(l3_idx)) };
                                line.text(" L3[");
                                line.hex(l3_idx as u64);
                                line.text("]=");
                                line.hex(l3_entry);
                            } else if l1_entry & 0x1 == 0x1 {
                                line.text(" (L2=block)");
                            } else {
                                line.text(" (L2=invalid)");
                            }
                        } else if l1_entry & 0x1 == 0x1 {
                            line.text(" (L1=block)");
                        } else {
                            line.text(" (L1=invalid)");
                        }
                    } else {
                        line.text(" (L0=invalid)");
                    }
                    line.text("\n");
                }

                // From userspace - terminate the process with SIGSEGV
                // Get current TTBR0 to find the process
                let page_table_phys = ttbr0 & !0xFFFF_0000_0000_0FFF;

                // The process exit below can retire this root. Leave it before
                // acquiring the process manager and freeing any resources.
                super::quiesce_ttbr0_for_exit();

                // Resolve the victim without holding the process-manager lock
                // across the scheduler-side non-runnable transition.
                let mut terminated = false;
                let mut already_terminated = false;
                let victim = resolve_el0_fault_victim(page_table_phys);
                if let Some((pid, was_terminated)) = victim {
                    let _ = crate::task::scheduler::with_scheduler(|sched| {
                        sched.terminate_process_threads(pid.as_u64());
                    });
                    if was_terminated {
                        already_terminated = true;
                    } else {
                        let batch = crate::task::scheduler::GroupBatchId::for_single_victim(pid.as_u64());
                        crate::task::scheduler::Scheduler::send_exit_expedite_sgi(pid.as_u64(), batch);
                        crate::signal::delivery::terminate_thread_group_peers(pid, el0_status);
                        crate::tracing::providers::process::trace_process_exit(
                            pid.as_u64() as u16, el0_status as i16 as u16);
                        let _ = crate::process::exit_process_and_retire(pid, el0_status);
                        terminated = true;
                    }
                }

                if terminated || already_terminated {
                    // CRITICAL: Mark the scheduler's thread as Terminated BEFORE
                    // switch_to_idle(). Without this, the scheduler still thinks
                    // the thread is Ready/Running and will re-dispatch it on
                    // another CPU, causing ERET to a freed address space.
                    terminate_current_scheduler_thread();
                    crate::task::scheduler::set_need_resched();

                    // CRITICAL: Set frame values BEFORE switch_to_idle() —
                    // if switch_to_idle hits a nested exception, the frame
                    // must already have safe ELR/SPSR for the assembly ERET path.
                    frame_ref.elr = crate::arch_impl::aarch64::idle_loop_arm64 as *const () as u64;
                    frame_ref.spsr = 0x5; // EL1h, DAIF clear (interrupts enabled)

                    set_idle_stack_for_eret();
                    crate::task::scheduler::switch_to_idle();
                    #[cfg(all(
                        target_arch = "aarch64",
                        any(
                            feature = "resume_pc_el1_oracle",
                            feature = "eret_zero_pc_oracle",
                            all(
                                feature = "resume_pc_el0_frame_oracle",
                                any(
                                    feature = "resume_pc_el0_kernel_oracle",
                                    feature = "resume_pc_el0_tid_oracle"
                                )
                            )
                        )
                    ))]
                    crate::task::ret_zero_pc_oracle::inject_el1_frame_resume_pc_if_armed(frame_ref);
                    return;
                }
            }

            dump_fatal_postmortem_once("DATA_ABORT");
            drop(fatal_uart_guard);
            if !from_el0 {
                route_el1_abort(esr, far, frame_ref.elr);
            }

            // Recover task faults and pre-handoff faults at a safe scheduling point.
            {
                let mut line = crate::serial_line::Line::new();
                line.text("[DATA_ABORT] deferring process cleanup\n");
            }
            defer_current_user_thread_sigsegv_exit("[DATA_ABORT]", frame as u64, from_el0);
            // EL1 may have faulted while holding SCHEDULER, so termination is
            // non-blocking there. Preserve the established EL0 path exactly.
            if from_el0 {
                terminate_current_scheduler_thread();
            } else if let Some(thread) = current_thread_lock_free() {
                crate::task::scheduler::terminate_thread_best_effort(thread.id());
            }
            crate::task::scheduler::set_need_resched();

            // CRITICAL: Set frame values BEFORE switch_to_idle_best_effort() —
            // if switch_to_idle panics or hits a nested exception, the frame
            // must already have safe ELR/SPSR for the assembly ERET path.
            frame_ref.elr = crate::arch_impl::aarch64::idle_loop_arm64 as *const () as u64;
            frame_ref.spsr = 0x5; // EL1h, interrupts enabled

            set_idle_stack_for_eret();
            // Use best_effort (try_lock) to avoid deadlock if SCHEDULER is held.
            crate::task::scheduler::switch_to_idle_best_effort();
        }

        exception_class::INSTRUCTION_ABORT_LOWER | exception_class::INSTRUCTION_ABORT_SAME => {
            #[cfg(feature = "profile")]
            let _profile_fault = crate::profile::FaultScope::enter();
            let frame_ref = unsafe { &mut *frame };
            let ifsc = (iss & 0x3F) as u16;
            let from_el0 = (frame_ref.spsr & 0xF) == 0;
            // An EL0 fetch from a private file mapping, as for data aborts.
            if from_el0 {
                // May sleep and restart (E2.9), with the regime released
                // before the signal.
                let outcome = {
                    let regime = crate::memory::fault::Regime::enter(true, true, false);
                    file_mapping_fault(far, iss, crate::memory::file_map::Access::Execute, from_el0, &regime)
                };
                match outcome.delivered() {
                    crate::memory::file_map::FaultOutcome::NotFile => {}
                    crate::memory::file_map::FaultOutcome::Signal(sig) => {
                        take_el0_fault_signal(frame_ref, sig, crate::memory::anon_map::fault_info(sig, far));
                        return;
                    }
                    _ => return,
                }
            }
            if from_el0 {
                EL0_INSTRUCTION_FAULTS.fetch_add(1, Ordering::Relaxed);
                // SIGSEGV (SIGBUS for a hardware error) for the thread's
                // handler; the default action ends the process.
                let (sig, code) = el0_abort_signal(ifsc as u32);
                let info = crate::signal::types::SigInfo::fault(code, far).from_trap(0, esr);
                if sig != crate::signal::constants::SIGSEGV {
                    take_el0_fault_signal(frame_ref, sig, info);
                    return;
                }
                if raise_el0_fault_signal(frame_ref, sig, info) {
                    return;
                }
            }
            let fatal_uart_guard = if from_el0 {
                None
            } else {
                Some(acquire_fatal_postmortem_uart())
            };

            let ttbr0: u64;
            unsafe {
                core::arch::asm!("mrs {}, ttbr0_el1", out(reg) ttbr0, options(nomem, nostack));
            }

            // Use raw UART for ALL output — serial_println! acquires a spin lock
            // that may already be held by this or another CPU, causing deadlock.
            {
                let mut line = crate::serial_line::Line::new();

                line.text("\n[INSTRUCTION_ABORT] FAR=");
                line.hex(far);
                line.text(" ELR=");
                line.hex(frame_ref.elr);
                line.text(" ESR=");
                line.hex(esr);
                line.text(" IFSC=");
                line.hex(ifsc as u64);
                line.text(" TTBR0=");
                line.hex(ttbr0);
                line.text(" from_el0=");
                line.char(if from_el0 { b'1' } else { b'0' });
                line.text("\n");

                if !from_el0 {
                    let cpu_id =
                        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
                    dump_el1_fatal_frame_and_dispatch_trace(
                        "INSTRUCTION_ABORT",
                        frame_ref,
                        esr,
                        far,
                        cpu_id,
                    );
                    if let Some(thread) = current_thread_lock_free() {
                        if thread.inline_schedule_saved_sp != 0 {
                            let current_sp = frame as u64 + 272;
                            let current_slot20 = unsafe {
                                core::ptr::read_volatile((current_sp + 0x20) as *const u64)
                            };
                            let saved_slot20 = unsafe {
                                core::ptr::read_volatile(
                                    (thread.inline_schedule_saved_sp + 0x20) as *const u64,
                                )
                            };
                            line.text("\n[EL1_INLINE_ABORT] tid=");
                            line.dec(thread.id());
                            line.text(" x29=");
                            line.hex(frame_ref.x29);
                            line.text(" x30=");
                            line.hex(frame_ref.x30);
                            line.text(" sp=");
                            line.hex(current_sp);
                            line.text(" slot20=");
                            line.hex(current_slot20);
                            line.text(" saved_sp=");
                            line.hex(thread.inline_schedule_saved_sp);
                            line.text(" saved_lr=");
                            line.hex(thread.inline_schedule_caller_lr);
                            line.text(" saved_slot20=");
                            line.hex(saved_slot20);
                            line.text("\n");
                            crate::tracing::record_event(
                                crate::tracing::TraceEventType::EL1_INLINE_ABORT,
                                0,
                                frame_ref.x30 as u32,
                            );
                        }
                    }

                    if frame_ref.elr < 0x1000 {
                        crate::tracing::record_event(
                            crate::tracing::TraceEventType::FATAL_CPU_TRACE_MARKER,
                            0,
                            frame_ref.elr as u32,
                        );
                        crate::tracing::record_event(
                            crate::tracing::TraceEventType::FATAL_CPU_TRACE_MARKER,
                            1,
                            frame_ref.x30 as u32,
                        );
                        crate::tracing::output::dump_buffer(cpu_id);
                    }

                    dump_fatal_postmortem_once("INSTRUCTION_ABORT");
                }

                // Register dump for EL0 instruction abort at low address —
                // helps diagnose whether context switch corrupted a register
                // (e.g., x30=0x18 → ret jumps to 0x18) vs a BWM code bug.
                if from_el0 && frame_ref.elr < 0x1000 {
                    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id();
                    line.text("\n[EL0_DIAG] cpu=");
                    line.dec(cpu_id as u64);
                    if let Some(tid) = crate::task::scheduler::current_thread_id() {
                        line.text(" tid=");
                        line.dec(tid);
                    }
                    line.text("\n  x0=");
                    line.hex(frame_ref.x0);
                    line.text(" x1=");
                    line.hex(frame_ref.x1);
                    line.text(" x8=");
                    line.hex(frame_ref.x8);
                    line.text("\n  x16=");
                    line.hex(frame_ref.x16);
                    line.text(" x17=");
                    line.hex(frame_ref.x17);
                    line.text(" x29=");
                    line.hex(frame_ref.x29);
                    line.text(" x30=");
                    line.hex(frame_ref.x30);
                    let sp_el0: u64;
                    unsafe {
                        core::arch::asm!("mrs {}, sp_el0", out(reg) sp_el0, options(nomem, nostack));
                    }
                    line.text("\n  sp_el0=");
                    line.hex(sp_el0);
                    line.text("\n");
                }

                if !from_el0
                    && frame_ref.elr < 0x1000
                    && !PC_ALIGN_VERBOSE_CAPTURED.swap(true, Ordering::Relaxed)
                {
                    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id();
                    line.text("\n[DIAG] ELR=");
                    line.hex(frame_ref.elr);
                    line.text(" from EL1 cpu=");
                    line.dec(cpu_id as u64);
                    let current_thread = current_thread_lock_free();
                    if let Some(thread) = current_thread {
                        line.text(" tid=");
                        line.dec(thread.id());
                        line.text(" name=");
                        line.text(&thread.name);
                    }
                    // Full register dump — ALL registers, not just a subset
                    line.text("\n  x0=");
                    line.hex(frame_ref.x0);
                    line.text(" x1=");
                    line.hex(frame_ref.x1);
                    line.text(" x2=");
                    line.hex(frame_ref.x2);
                    line.text(" x3=");
                    line.hex(frame_ref.x3);
                    line.text("\n  x4=");
                    line.hex(frame_ref.x4);
                    line.text(" x5=");
                    line.hex(frame_ref.x5);
                    line.text(" x6=");
                    line.hex(frame_ref.x6);
                    line.text(" x7=");
                    line.hex(frame_ref.x7);
                    line.text("\n  x8=");
                    line.hex(frame_ref.x8);
                    line.text(" x9=");
                    line.hex(frame_ref.x9);
                    line.text(" x10=");
                    line.hex(frame_ref.x10);
                    line.text(" x11=");
                    line.hex(frame_ref.x11);
                    line.text("\n  x12=");
                    line.hex(frame_ref.x12);
                    line.text(" x13=");
                    line.hex(frame_ref.x13);
                    line.text(" x14=");
                    line.hex(frame_ref.x14);
                    line.text(" x15=");
                    line.hex(frame_ref.x15);
                    line.text("\n  x16=");
                    line.hex(frame_ref.x16);
                    line.text(" x17=");
                    line.hex(frame_ref.x17);
                    line.text(" x18=");
                    line.hex(frame_ref.x18);
                    line.text(" x19=");
                    line.hex(frame_ref.x19);
                    line.text("\n  x20=");
                    line.hex(frame_ref.x20);
                    line.text(" x21=");
                    line.hex(frame_ref.x21);
                    line.text(" x22=");
                    line.hex(frame_ref.x22);
                    line.text(" x23=");
                    line.hex(frame_ref.x23);
                    line.text("\n  x24=");
                    line.hex(frame_ref.x24);
                    line.text(" x25=");
                    line.hex(frame_ref.x25);
                    line.text(" x26=");
                    line.hex(frame_ref.x26);
                    line.text(" x27=");
                    line.hex(frame_ref.x27);
                    line.text("\n  x28=");
                    line.hex(frame_ref.x28);
                    line.text(" x29=");
                    line.hex(frame_ref.x29);
                    line.text(" x30=");
                    line.hex(frame_ref.x30);
                    line.text("\n  spsr=");
                    line.hex(frame_ref.spsr);
                    line.text(" sp_at_frame=");
                    line.hex(frame_ref as *const _ as u64);

                    // Per-CPU state
                    let percpu_kst =
                        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::kernel_stack_top();
                    line.text("\n  percpu_kst=");
                    line.hex(percpu_kst);
                    let user_rsp: u64;
                    unsafe {
                        let percpu_base: u64;
                        core::arch::asm!("mrs {}, tpidr_el1", out(reg) percpu_base, options(nomem, nostack));
                        user_rsp = if percpu_base != 0 {
                            core::ptr::read_volatile((percpu_base + 40) as *const u64)
                        } else {
                            0
                        };
                    }
                    line.text(" user_rsp_scratch=");
                    line.hex(user_rsp);

                    // Last dispatched ELR/SPSR from per-CPU data
                    let dispatch_elr =
                        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::dispatch_elr();
                    let dispatch_spsr =
                        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::dispatch_spsr();
                    line.text("\n  last_dispatch_elr=");
                    line.hex(dispatch_elr);
                    line.text(" last_dispatch_spsr=");
                    line.hex(dispatch_spsr);

                    if let Some(thread) = current_thread {
                        let thread_kst = thread
                            .kernel_stack_top
                            .map(|value| value.as_u64())
                            .unwrap_or(0);
                        line.text(" thread_kst=");
                        line.hex(thread_kst);
                    }

                    // Stack classification
                    let frame_addr = frame_ref as *const _ as u64;
                    let boot_stack_base = super::constants::percpu_stack_region_base();
                    let boot_stack_end =
                        boot_stack_base + super::constants::PERCPU_STACK_REGION_SIZE as u64;
                    // A kernel stack is mapped only from its bottom to its
                    // top; the window around it holds guard pages and
                    // unmapped VA, so the outer frame must end inside the
                    // same stack as this one.
                    let kernel_stack_top = crate::memory::kernel_stack::kernel_stack_slot_of(frame_addr)
                        .map(crate::memory::kernel_stack::kernel_stack_slot_top);
                    line.text("\n");
                    dump_stack_classification(frame_addr);

                    // DISPATCH TRACE: last 8 dispatches on this CPU
                    line.text("  DISPATCH_TRACE cpu=");
                    line.dec(cpu_id as u64);
                    line.text(":\n");
                    crate::arch_impl::aarch64::context_switch::dump_dispatch_trace(cpu_id as usize);

                    // OUTER FRAME: Read the frame 272 bytes above (if on a valid stack)
                    let outer_frame_addr = frame_addr + 272;
                    if outer_frame_addr + 272 <= boot_stack_end
                        || kernel_stack_top.is_some_and(|top| outer_frame_addr + 272 <= top)
                    {
                        let outer = outer_frame_addr as *const u64;
                        unsafe {
                            let outer_x30 = core::ptr::read_volatile(outer.add(30));
                            let outer_elr = core::ptr::read_volatile(outer.add(31));
                            let outer_spsr = core::ptr::read_volatile(outer.add(32));
                            line.text("  OUTER_FRAME(stale?): elr=");
                            line.hex(outer_elr);
                            line.text(" x30=");
                            line.hex(outer_x30);
                            line.text(" spsr=");
                            line.hex(outer_spsr);
                        }
                    }
                    line.text("\n");
                }
            }
            drop(fatal_uart_guard);

            if !from_el0 {
                route_el1_abort(esr, far, frame_ref.elr);
            }

            if from_el0 {
                crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_ENTRY_FAULT);
                // From userspace - terminate the process with SIGSEGV
                let page_table_phys = ttbr0 & !0xFFFF_0000_0000_0FFF;

                // Install the kernel root before pm.exit_process can retire
                // the faulting userspace root.
                super::quiesce_ttbr0_for_exit();

                let mut terminated = false;
                let mut already_terminated = false;
                let mut killed_pid: u64 = 0;
                let victim = resolve_el0_fault_victim(page_table_phys);
                if let Some((pid, was_terminated)) = victim {
                    let _ = crate::task::scheduler::with_scheduler(|sched| {
                        sched.terminate_process_threads(pid.as_u64());
                    });
                    if was_terminated {
                        already_terminated = true;
                    } else {
                        killed_pid = pid.as_u64();
                        let batch = crate::task::scheduler::GroupBatchId::for_single_victim(pid.as_u64());
                        crate::task::scheduler::Scheduler::send_exit_expedite_sgi(pid.as_u64(), batch);
                        crate::signal::delivery::terminate_thread_group_peers(pid, -11);
                        crate::tracing::providers::process::trace_process_exit(
                            pid.as_u64() as u16, (-11i16) as u16);
                        let _ = crate::process::exit_process_and_retire(pid, -11);
                        terminated = true;
                    }
                }
                // Lock-free diagnostic AFTER releasing process manager lock
                if terminated {
                    let mut line = crate::serial_line::Line::new();

                    line.text("[INSTRUCTION_ABORT] Terminating PID ");
                    line.dec(killed_pid);
                    line.text(" (SIGSEGV)\n");
                }

                if terminated || already_terminated {
                    terminate_current_scheduler_thread();
                    crate::task::scheduler::set_need_resched();
                    // CRITICAL: Set frame values BEFORE switch_to_idle()
                    frame_ref.elr = crate::arch_impl::aarch64::idle_loop_arm64 as *const () as u64;
                    frame_ref.spsr = 0x5; // EL1h, DAIF clear (interrupts enabled)

                    set_idle_stack_for_eret();
                    crate::task::scheduler::switch_to_idle();
                    #[cfg(all(
                        target_arch = "aarch64",
                        any(
                            feature = "resume_pc_el1_oracle",
                            feature = "eret_zero_pc_oracle",
                            all(
                                feature = "resume_pc_el0_frame_oracle",
                                any(
                                    feature = "resume_pc_el0_kernel_oracle",
                                    feature = "resume_pc_el0_tid_oracle"
                                )
                            )
                        )
                    ))]
                    crate::task::ret_zero_pc_oracle::inject_el1_frame_resume_pc_if_armed(frame_ref);
                    return;
                }
            }

            // From kernel or couldn't terminate — defer full process cleanup to
            // the next safe scheduling point, then redirect to idle.
            // CRITICAL: Set frame values BEFORE switch_to_idle_best_effort() —
            // if switch_to_idle panics or hits a nested exception, the frame
            // must already have safe ELR/SPSR for the assembly ERET path.
            {
                let mut line = crate::serial_line::Line::new();

                line.text("[INSTRUCTION_ABORT] deferring process cleanup\n");
            }
            defer_current_user_thread_sigsegv_exit(
                "[INSTRUCTION_ABORT]",
                frame as u64,
                from_el0,
            );
            // EL1 may have faulted while holding SCHEDULER, so termination is
            // non-blocking there. Preserve the established EL0 path exactly.
            if from_el0 {
                terminate_current_scheduler_thread();
            } else if let Some(thread) = current_thread_lock_free() {
                crate::task::scheduler::terminate_thread_best_effort(thread.id());
            }
            crate::task::scheduler::set_need_resched();
            frame_ref.elr = crate::arch_impl::aarch64::idle_loop_arm64 as *const () as u64;
            frame_ref.spsr = 0x5; // EL1h, DAIF clear (interrupts enabled)

            set_idle_stack_for_eret();
            // Use best_effort (try_lock) to avoid deadlock if SCHEDULER is held.
            crate::task::scheduler::switch_to_idle_best_effort();
        }

        exception_class::BRK_AARCH64 => {
            let frame = unsafe { &mut *frame };
            let from_el0 = (frame.spsr & 0xF) == 0;
            if from_el0 {
                // From EL0: SIGTRAP at the BRK, which is not stepped over, as
                // on Linux; a handler that returns runs it again unless it
                // moves the PC.
                let pc = frame.elr;
                take_el0_fault_signal(
                    frame,
                    crate::signal::constants::SIGTRAP,
                    crate::signal::types::SigInfo::fault(crate::signal::constants::TRAP_BRKPT, pc)
                        .from_trap(0, esr),
                );
                return;
            }
            let imm = iss & 0xFFFF;
            // The E2.9 sync-return kernel tests' fixed points.
            #[cfg(feature = "boot_tests")]
            if super::sync_return_probe::on_brk(frame, imm) {
                return;
            }
            crate::serial_println!("[exception] Breakpoint (BRK #{}) at {:#x}", imm, frame.elr);
            // Skip the BRK instruction
            frame.elr += 4;
        }

        // Debug exceptions taken from EL0: a hardware breakpoint, a software
        // step or a watchpoint. SIGTRAP, reporting the instruction, or for a
        // watchpoint the data address.
        exception_class::BREAKPOINT_LOWER
        | exception_class::SOFTWARE_STEP_LOWER
        | exception_class::WATCHPOINT_LOWER => {
            let frame = unsafe { &mut *frame };
            // These classes are taken only from a lower exception level.
            let from_el0 = (frame.spsr & 0xF) == 0;
            if from_el0 {
                let (code, addr) = match ec {
                    exception_class::SOFTWARE_STEP_LOWER => (crate::signal::constants::TRAP_TRACE, frame.elr),
                    exception_class::WATCHPOINT_LOWER => (crate::signal::constants::TRAP_HWBKPT, far),
                    _ => (crate::signal::constants::TRAP_HWBKPT, frame.elr),
                };
                take_el0_fault_signal(
                    frame,
                    crate::signal::constants::SIGTRAP,
                    crate::signal::types::SigInfo::fault(code, addr).from_trap(0, esr),
                );
            }
        }

        exception_class::SP_ALIGNMENT => {
            // SP alignment fault — redirect to idle to avoid hang.
            let frame_ref = unsafe { &mut *frame };
            let from_el0 = (frame_ref.spsr & 0xF) == 0;
            // From EL0: SIGBUS for the thread's handler, reporting the stack
            // pointer, as Linux does; the default action ends the process.
            if from_el0 {
                if raise_el0_fault_signal(
                    frame_ref,
                    crate::signal::constants::SIGBUS,
                    crate::signal::types::SigInfo::fault(
                        crate::signal::constants::BUS_ADRALN,
                        super::context::read_sp_el0(),
                    )
                    .from_trap(0, esr),
                ) {
                    return;
                }
            }
            {
                let mut line = crate::serial_line::Line::new();

                line.text("\n[SP_ALIGN] ELR=");
                line.hex(frame_ref.elr);
                line.text(" FAR=");
                line.hex(far);
                line.text(" from_el0=");
                line.char(if from_el0 { b'1' } else { b'0' });
                line.text("\n");
            }
            if !from_el0 {
                let cpu_id =
                    crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
                dump_el1_fatal_frame_and_dispatch_trace(
                    "SP_ALIGN",
                    frame_ref,
                    esr,
                    far,
                    cpu_id,
                );
            }
            if from_el0 {
                crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_ENTRY_FAULT);
                let ttbr0: u64;
                unsafe {
                    core::arch::asm!("mrs {}, ttbr0_el1", out(reg) ttbr0, options(nomem, nostack));
                }
                let page_table_phys = ttbr0 & !0xFFFF_0000_0000_0FFF;
                super::quiesce_ttbr0_for_exit();
                let victim = resolve_el0_fault_victim(page_table_phys);
                if let Some((pid, was_terminated)) = victim {
                    let _ = crate::task::scheduler::with_scheduler(|sched| {
                        sched.terminate_process_threads(pid.as_u64());
                    }); if !was_terminated { let batch = crate::task::scheduler::GroupBatchId::for_single_victim(pid.as_u64()); crate::task::scheduler::Scheduler::send_exit_expedite_sgi(pid.as_u64(), batch); }
                    if !was_terminated {
                        crate::signal::delivery::terminate_thread_group_peers(
                            pid,
                            -(crate::signal::constants::SIGBUS as i32),
                        );
                    }
                    let _ = crate::process::exit_process_and_retire(
                        pid,
                        -(crate::signal::constants::SIGBUS as i32),
                    );
                }
                terminate_current_scheduler_thread();
            }
            // CRITICAL: Set frame values BEFORE switch_to_idle_best_effort()
            frame_ref.elr = crate::arch_impl::aarch64::idle_loop_arm64 as *const () as u64;
            frame_ref.spsr = 0x5;

            set_idle_stack_for_eret();
            crate::task::scheduler::switch_to_idle_best_effort();
        }

        // PC alignment fault (EC=0x22) — CPU tried to execute at a misaligned address.
        // This happens when a thread's ELR is corrupted to a non-4-byte-aligned value
        // (e.g., 0x3). Redirect to idle instead of hanging.
        0x22 => {
            let frame_ref = unsafe { &mut *frame };
            let from_el0 = (frame_ref.spsr & 0xF) == 0;
            if from_el0 {
                EL0_INSTRUCTION_FAULTS.fetch_add(1, Ordering::Relaxed);
                // SIGBUS for the thread's handler; the default action ends
                // the process below.
                if raise_el0_fault_signal(
                    frame_ref,
                    crate::signal::constants::SIGBUS,
                    crate::signal::types::SigInfo::fault(crate::signal::constants::BUS_ADRALN, far)
                        .from_trap(0, esr),
                ) {
                    return;
                }
            }
            let verbose = PC_ALIGN_VERBOSE_CAPTURED
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok();
            {
                let mut line = crate::serial_line::Line::new();

                let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id();
                line.text("\n[PC_ALIGN] ELR=");
                line.hex(frame_ref.elr);
                line.text(" FAR=");
                line.hex(far);
                line.text(" from_el0=");
                line.char(if from_el0 { b'1' } else { b'0' });
                line.text(" cpu=");
                line.dec(cpu_id as u64);
                if verbose {
                    if !from_el0 {
                        line.text("\n");
                        dump_el1_fatal_frame_and_dispatch_trace(
                            "PC_ALIGN",
                            frame_ref,
                            esr,
                            far,
                            cpu_id as usize,
                        );
                    }
                    let dispatch_elr =
                        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::dispatch_elr();
                    let dispatch_spsr =
                        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::dispatch_spsr();
                    let sp = frame_ref as *const _ as u64 + 272;
                    line.text(" sp=");
                    line.hex(sp);
                    line.text("\n  x29=");
                    line.hex(frame_ref.x29);
                    line.text(" x30=");
                    line.hex(frame_ref.x30);
                    line.text(" x0=");
                    line.hex(frame_ref.x0);
                    line.text(" x1=");
                    line.hex(frame_ref.x1);
                    if from_el0 {
                        if let Some(tid) = crate::task::scheduler::current_thread_id() {
                            line.text("\n  current_tid=");
                            line.dec(tid);
                            if let Some(dump) = crate::task::scheduler::try_dump_state() {
                                if let Some(thread) = dump.threads.iter().find(|t| t.id == tid) {
                                    line.text(" owner_pid=");
                                    line.dec(thread.owner_pid);
                                    line.text(" bis=");
                                    line.char(if thread.blocked_in_syscall {
                                        b'1'
                                    } else {
                                        b'0'
                                    });
                                    line.text(" saved_elr=");
                                    line.hex(thread.elr_el1);
                                    line.text(" saved_x30=");
                                    line.hex(thread.x30);
                                }
                            }
                        }
                    } else if let Some(thread) = current_thread_lock_free() {
                        line.text("\n  current_tid=");
                        line.dec(thread.id());
                        line.text(" owner_pid=");
                        line.dec(thread.owner_pid.unwrap_or(0));
                        line.text(" bis=");
                        line.char(if thread.blocked_in_syscall {
                            b'1'
                        } else {
                            b'0'
                        });
                        line.text(" saved_elr=");
                        line.hex(thread.context.elr_el1);
                        line.text(" saved_x30=");
                        line.hex(thread.context.x30);
                    }
                    line.text("\n  last_dispatch_elr=");
                    line.hex(dispatch_elr);
                    line.text(" last_dispatch_spsr=");
                    line.hex(dispatch_spsr);
                    line.text("\n  stack[0]=");
                    line.hex(unsafe { core::ptr::read_volatile(sp as *const u64) });
                    line.text(" stack[1]=");
                    line.hex(unsafe { core::ptr::read_volatile((sp + 8) as *const u64) });
                    line.text(" stack[2]=");
                    line.hex(unsafe { core::ptr::read_volatile((sp + 16) as *const u64) });
                    line.text(" stack[3]=");
                    line.hex(unsafe { core::ptr::read_volatile((sp + 24) as *const u64) });
                }
                line.text("\n");
            }
            if from_el0 {
                crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_ENTRY_FAULT);
                let ttbr0: u64;
                unsafe {
                    core::arch::asm!("mrs {}, ttbr0_el1", out(reg) ttbr0, options(nomem, nostack));
                }
                let page_table_phys = ttbr0 & !0xFFFF_0000_0000_0FFF;
                super::quiesce_ttbr0_for_exit();
                let victim = resolve_el0_fault_victim(page_table_phys);
                if let Some((pid, was_terminated)) = victim {
                    let _ = crate::task::scheduler::with_scheduler(|sched| {
                        sched.terminate_process_threads(pid.as_u64());
                    }); if !was_terminated { let batch = crate::task::scheduler::GroupBatchId::for_single_victim(pid.as_u64()); crate::task::scheduler::Scheduler::send_exit_expedite_sgi(pid.as_u64(), batch); }
                    if !was_terminated {
                        crate::signal::delivery::terminate_thread_group_peers(
                            pid,
                            -(crate::signal::constants::SIGBUS as i32),
                        );
                    }
                    let _ = crate::process::exit_process_and_retire(
                        pid,
                        -(crate::signal::constants::SIGBUS as i32),
                    );
                }
                terminate_current_scheduler_thread();
            }
            // CRITICAL: Set frame values BEFORE switch_to_idle_best_effort()
            frame_ref.elr = crate::arch_impl::aarch64::idle_loop_arm64 as *const () as u64;
            frame_ref.spsr = 0x5;

            set_idle_stack_for_eret();
            crate::task::scheduler::switch_to_idle_best_effort();
        }

        // A FEAT_MOPS user copy that moved to a CPU using the other algorithm
        // (Memory Copy exception) or lacking the feature (undefined
        // instruction): the copy resumes in its narrow routine from the
        // progress its registers record.
        exception_class::MEMORY_COPY_SET | exception_class::UNKNOWN
            if unsafe { (*frame).spsr & 0xF } != 0
                && crate::syscall::userptr::uaccess_mops_resume(unsafe { (*frame).elr })
                    .is_some() =>
        {
            let frame_ref = unsafe { &mut *frame };
            if let Some(resume) = crate::syscall::userptr::uaccess_mops_resume(frame_ref.elr) {
                frame_ref.elr = resume;
            }
            return;
        }

        _ => {
            // An undefined instruction, a system-register access the kernel does
            // not grant or emulate, or a trapped floating-point exception at EL0:
            // SIGILL or SIGFPE, delivered on this exception's return, where the
            // handler runs or the default action ends the process.
            let from_el0 = unsafe { (*frame).spsr & 0xF } == 0;
            if from_el0
                && matches!(
                    ec,
                    exception_class::UNKNOWN
                        | exception_class::SYSTEM_REGISTER
                        | exception_class::FP_EXCEPTION
                )
            {
                let frame_ref = unsafe { &mut *frame };
                let pc = frame_ref.elr;
                let (sig, code) = if ec != exception_class::FP_EXCEPTION {
                    (crate::signal::constants::SIGILL, crate::signal::constants::ILL_ILLOPC)
                } else {
                    use crate::signal::constants::*;
                    // ISS: IOF, DZF, OFF, UFF, IXF in bits 0-4.
                    let code = match iss & 0x1f {
                        flags if flags & 0x1 != 0 => FPE_FLTINV,
                        flags if flags & 0x2 != 0 => FPE_FLTDIV,
                        flags if flags & 0x4 != 0 => FPE_FLTOVF,
                        flags if flags & 0x8 != 0 => FPE_FLTUND,
                        flags if flags & 0x10 != 0 => FPE_FLTRES,
                        _ => FPE_FLTINV,
                    };
                    (SIGFPE, code)
                };
                take_el0_fault_signal(
                    frame_ref,
                    sig,
                    crate::signal::types::SigInfo::fault(code, pc).from_trap(0, esr),
                );
                return;
            }
            if unsafe { (*frame).spsr & 0xF } != 0 {
                handle_unhandled_el1_exception(unsafe { &*frame }, ec, esr, far);
            }
            // Mask all interrupts to prevent cascading exceptions on SMP
            // (timer IRQs cause context switches that schedule more threads
            // onto this CPU, each hitting the same unhandled exception)
            unsafe {
                core::arch::asm!("msr daifset, #0xf", options(nomem, nostack));
            }
            super::irq_mask_account::opened();
            let frame_ref = unsafe { &mut *frame };
            let fatal_uart_guard = acquire_fatal_postmortem_uart();
            // Use lock-free raw UART — serial_println! acquires a spinlock that may be
            // held by another CPU, causing deadlock when this exception fires during a
            // context switch that already holds the scheduler lock.
            {
                let mut line = crate::serial_line::Line::new();

                let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id();
                line.text("[UNHANDLED_EC] cpu=");
                line.dec(cpu_id as u64);
                line.text(" EC=");
                line.hex(ec as u64);
                line.text(" ELR=");
                line.hex(frame_ref.elr);
                line.text("\n");

                // Full fatal register dump. EC=0xe (Illegal Execution State) means
                // an ERET restored an illegal PSTATE — we MUST see SPSR/ESR/FAR plus
                // the GP registers to confirm which stale ELR/SPSR was restored.
                // This is the fatal park path (interrupts already masked above), so
                // a full dump is appropriate; uses the same lock-free raw_uart path
                // as the [UNHANDLED_EC] line.
                // SP at crash time = frame address + 272 (exception frame size),
                // matching the convention used by the other fatal handlers.
                let sp_at_crash = frame_ref as *const _ as u64 + 272;
                line.text("[FATAL_REGS] cpu=");
                line.dec(cpu_id as u64);
                line.text(" spsr=");
                line.hex(frame_ref.spsr);
                line.text(" esr=");
                line.hex(esr);
                line.text(" far=");
                line.hex(far);
                line.text(" elr=");
                line.hex(frame_ref.elr);
                line.text(" sp=");
                line.hex(sp_at_crash);
                line.text("\n  x0=");
                line.hex(frame_ref.x0);
                line.text(" x1=");
                line.hex(frame_ref.x1);
                line.text(" x2=");
                line.hex(frame_ref.x2);
                line.text(" x3=");
                line.hex(frame_ref.x3);
                line.text("\n  x4=");
                line.hex(frame_ref.x4);
                line.text(" x5=");
                line.hex(frame_ref.x5);
                line.text(" x6=");
                line.hex(frame_ref.x6);
                line.text(" x7=");
                line.hex(frame_ref.x7);
                line.text("\n  x8=");
                line.hex(frame_ref.x8);
                line.text(" x9=");
                line.hex(frame_ref.x9);
                line.text(" x10=");
                line.hex(frame_ref.x10);
                line.text(" x11=");
                line.hex(frame_ref.x11);
                line.text("\n  x12=");
                line.hex(frame_ref.x12);
                line.text(" x13=");
                line.hex(frame_ref.x13);
                line.text(" x14=");
                line.hex(frame_ref.x14);
                line.text(" x15=");
                line.hex(frame_ref.x15);
                line.text("\n  x16=");
                line.hex(frame_ref.x16);
                line.text(" x17=");
                line.hex(frame_ref.x17);
                line.text(" x18=");
                line.hex(frame_ref.x18);
                line.text(" x19=");
                line.hex(frame_ref.x19);
                line.text("\n  x20=");
                line.hex(frame_ref.x20);
                line.text(" x21=");
                line.hex(frame_ref.x21);
                line.text(" x22=");
                line.hex(frame_ref.x22);
                line.text(" x23=");
                line.hex(frame_ref.x23);
                line.text("\n  x24=");
                line.hex(frame_ref.x24);
                line.text(" x25=");
                line.hex(frame_ref.x25);
                line.text(" x26=");
                line.hex(frame_ref.x26);
                line.text(" x27=");
                line.hex(frame_ref.x27);
                line.text("\n  x28=");
                line.hex(frame_ref.x28);
                line.text(" x29=");
                line.hex(frame_ref.x29);
                line.text(" x30=");
                line.hex(frame_ref.x30);
                line.text("\n");

                // This fatal dump runs with DAIF masked on an exception-report path
                // that an EL1 fault can reach, so it must consult only the per-CPU
                // published thread pointer and never take the SCHEDULER lock (#597).
                if let Some(thread) = current_thread_lock_free() {
                    let tid = thread.id();
                    line.text("[FATAL_THREAD] tid=");
                    line.dec(tid);
                    line.text(" saved_by_inline_schedule=");
                    line.dec(if thread.saved_by_inline_schedule {
                        1
                    } else {
                        0
                    });
                    line.text(" ctx_elr_el1=");
                    line.hex(thread.context.elr_el1);
                    line.text("\n");
                }

                // [SAVE_SKEW]: lock-free per-CPU record from the context-save path
                // (context_switch.rs). Present iff the save site detected idle's
                // register file being saved into a NON-idle thread's context — the
                // confirmed proximate cause of this EC=0x0/EC=0xe crash. The fields
                // distinguish the two candidate upstream writers:
                //   - old_id != cpu_state_tid  ⇒ cpu_state/old_id skew (candidate 1):
                //       the save target names a different thread than cpu_state
                //       believes is current on this CPU.
                //   - old_id == cpu_state_tid AND frame_x26 ∈ idle-loop range (or
                //     frame_x19 == &DEFERRED_REQUEUE) ⇒ KSTACK-pool aliasing
                //     (candidate 2): the frame on THIS thread's stack is actually
                //     idle's register file; frame_sp / sp_reused tell whether it
                //     sits in the reused fork-kstack region.
                // All-CPU readout: the single faulting cpu_id's slot is not
                // sufficient (see dump_all_save_skew_snapshots doc comment) —
                // the bad save can happen on a peer CPU that never faults.
                crate::arch_impl::aarch64::context_switch::dump_all_save_skew_snapshots();

                // [cpu_state_history]: per-CPU (setter_id, old->new) write-history
                // ring for cpu_state[cpu].current_thread (scheduler.rs setter-id
                // table above dump_cpu_state_history). Names which of the known
                // writers (commit_cpu_state_after_save, switch_to_idle,
                // switch_to_idle_best_effort, register_idle_thread,
                // init_with_current, set_current_thread,
                // fix_stale_current_thread_when_idle_executing) last touched
                // cpu_state on each implicated CPU. Dumped for the faulting
                // CPU plus every other CPU whose SAVE_SKEW slot fired (see
                // dump_cpu_state_history_postmortem doc comment). Lock-free
                // (atomics only, no locks) and record-only -- no behavior
                // change.
                crate::task::scheduler::dump_cpu_state_history_postmortem(cpu_id as usize);

                // [DISPATCH_MISMATCH]: lock-free per-CPU record from the
                // dispatch-finalization path (context_switch.rs). Present iff
                // a frame's elr diverged from its thread's authoritative
                // context.elr_el1 at the moment the frame was about to be
                // consumed for ERET or ret-based kernel resume — i.e. the
                // frame was never (fully) rebuilt from context, which is
                // exactly the "stale frame" hazard this crash traces back to.
                // Diagnostic only, all-CPU (mirrors SAVE_SKEW above).
                crate::arch_impl::aarch64::context_switch::dump_all_dispatch_mismatch_snapshots();

                // [ERET_ANOMALY]: lock-free per-CPU record taken at the two
                // ERET *consumer* sites (context_switch.rs) — right after
                // dispatch_thread_locked returns and right before the frame
                // is handed to aarch64_enter_exception_frame/aarch64_ret_to_
                // kernel_context. Present iff, at that later point, the
                // frame's elr still diverges from the thread's context.elr_el1
                // OR the frame carries idle's live register-file fingerprint
                // (frame_is_idle_register_file). Complements DISPATCH_MISMATCH
                // by also catching post-finalize clobbers. Each printed line
                // also carries the OWNER-TID CANARY (owner_tid_canary): the
                // tid dispatch_thread_locked most recently *finalized* a frame
                // for on that CPU, which can reveal a stale canary if an
                // intervening dispatch path skipped finalization entirely.
                // Diagnostic only, all-CPU (mirrors SAVE_SKEW/DISPATCH_MISMATCH
                // above).
                crate::arch_impl::aarch64::context_switch::dump_all_eret_frame_anomaly_snapshots();

                // [INLINE_SAVE_SKEW]: lock-free per-CPU record from the
                // inline-schedule (cooperative-yield) save path in
                // schedule_from_kernel (context_switch.rs) -- the OTHER save
                // writer, distinct from the exception-frame save path that
                // SAVE_SKEW covers. Present iff idle was actually executing
                // on this CPU but the scheduling decision picked a non-idle
                // `old_id` with the opposite idle/non-idle class, in either
                // direction. Diagnostic only, all-CPU (mirrors SAVE_SKEW /
                // ERET_ANOMALY above).
                crate::arch_impl::aarch64::context_switch::dump_all_inline_save_skew_snapshots();
            }
            dump_fatal_postmortem_once("UNHANDLED_EC");
            drop(fatal_uart_guard);
            crate::graphics::boot_screen::show_recoverable_fault(esr, far, frame_ref.elr);
            // Redirect to idle instead of hanging — allows system to recover.
            // CRITICAL: Set frame values BEFORE switch_to_idle_best_effort()
            frame_ref.elr = crate::arch_impl::aarch64::idle_loop_arm64 as *const () as u64;
            frame_ref.spsr = 0x5;

            set_idle_stack_for_eret();
            crate::task::scheduler::switch_to_idle_best_effort();
        }
    }
    #[cfg(all(
        target_arch = "aarch64",
        any(
            feature = "resume_pc_el1_oracle",
            feature = "eret_zero_pc_oracle",
            all(
                feature = "resume_pc_el0_frame_oracle",
                any(
                    feature = "resume_pc_el0_kernel_oracle",
                    feature = "resume_pc_el0_tid_oracle"
                )
            )
        )
    ))]
    crate::task::ret_zero_pc_oracle::inject_el1_frame_resume_pc_if_armed(unsafe { &mut *frame });
}

/// Syscall numbers (Linux/Breenix ABI compatible)
mod syscall_nums {
    // Core syscalls
    pub const EXIT: u64 = 0;
    pub const WRITE: u64 = 1;
    pub const READ: u64 = 2;
    pub const YIELD: u64 = 3; // Breenix: sched_yield
    pub const GET_TIME: u64 = 4; // Breenix: get_time (deprecated)
    pub const CLOSE: u64 = 6; // Breenix: close
    pub const BRK: u64 = 12; // Linux: brk

    // Process syscalls
    pub const GETPID: u64 = 39;
    pub const GETTID: u64 = 186;
    pub const CLOCK_GETTIME: u64 = 228;
}

/// Handle a syscall from userspace (or kernel for testing)
///
/// Uses the SyscallFrame trait to extract arguments in an arch-agnostic way.
/// ARM64-native implementation handles syscalls directly.
fn handle_syscall(frame: &mut Aarch64ExceptionFrame) {
    let syscall_num = frame.syscall_number();
    let arg1 = frame.arg1();
    let arg2 = frame.arg2();
    let arg3 = frame.arg3();

    let result = match syscall_num {
        syscall_nums::EXIT => {
            let exit_code = arg1 as i32;
            crate::diag_println!("[syscall] exit({})", exit_code);
            crate::serial_println!();
            crate::serial_println!("========================================");
            crate::serial_println!("  Userspace Test Complete!");
            crate::serial_println!("  Exit code: {}", exit_code);
            crate::serial_println!("========================================");
            crate::serial_println!();

            // For now, just halt - real implementation would terminate the process
            loop {
                unsafe {
                    core::arch::asm!("wfi");
                }
            }
        }

        syscall_nums::WRITE => sys_write(arg1, arg2, arg3),

        syscall_nums::READ => {
            // For now, read is not implemented
            SyscallResult::Err(38) // ENOSYS
        }

        syscall_nums::YIELD => {
            // Yield does nothing for single-process kernel
            SyscallResult::Ok(0)
        }

        syscall_nums::GET_TIME => {
            // Legacy get_time syscall - return milliseconds
            let ms = crate::time::get_monotonic_time();
            SyscallResult::Ok(ms)
        }

        syscall_nums::CLOSE => {
            // Close syscall - no file descriptors yet, just succeed
            SyscallResult::Ok(0)
        }

        syscall_nums::BRK => {
            // brk syscall - memory management
            // For now, return success with same address (no-op)
            SyscallResult::Ok(arg1)
        }

        syscall_nums::GETPID => {
            // Return a fixed PID for now (1 = init)
            SyscallResult::Ok(1)
        }

        syscall_nums::GETTID => {
            // Return a fixed TID for now (1 = main thread)
            SyscallResult::Ok(1)
        }

        syscall_nums::CLOCK_GETTIME => sys_clock_gettime(arg1 as u32, arg2 as *mut Timespec),

        _ => {
            crate::serial_println!("[syscall] ENOSYS for syscall {}", syscall_num);
            SyscallResult::Err(38) // ENOSYS
        }
    };

    // Convert SyscallResult to i64 return value
    let return_value: i64 = match result {
        SyscallResult::Ok(val) => val as i64,
        SyscallResult::Err(errno) => -(errno as i64),
    };

    // Set return value (negative values indicate errors in Linux convention)
    frame.set_return_value(return_value as u64);
}

/// Timespec structure for clock_gettime
#[repr(C)]
#[derive(Copy, Clone)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

/// ARM64 sys_write implementation
fn sys_write(fd: u64, buf: u64, count: u64) -> SyscallResult {
    // Only support stdout (1) and stderr (2) for now
    if fd != 1 && fd != 2 {
        return SyscallResult::Err(9); // EBADF
    }

    // Validate buffer pointer (basic check)
    if buf == 0 {
        return SyscallResult::Err(14); // EFAULT
    }

    // The legacy exception dispatcher shares the same record producer as
    // the normal stdio and /dev/console paths, rather than printing bytes as
    // unrelated kernel diagnostics.
    let bytes = unsafe { core::slice::from_raw_parts(buf as *const u8, count as usize) };
    crate::tty::driver::write_unprocessed(bytes);

    SyscallResult::Ok(count)
}

/// ARM64 sys_clock_gettime implementation
fn sys_clock_gettime(clock_id: u32, user_timespec_ptr: *mut Timespec) -> SyscallResult {
    // Validate pointer
    if user_timespec_ptr.is_null() {
        return SyscallResult::Err(14); // EFAULT
    }

    // Get time from the arch-agnostic time module
    let (tv_sec, tv_nsec) = match clock_id {
        0 => {
            // CLOCK_REALTIME
            crate::time::get_real_time_ns()
        }
        1 => {
            // CLOCK_MONOTONIC
            let (secs, nanos) = crate::time::get_monotonic_time_ns();
            (secs as i64, nanos as i64)
        }
        _ => {
            return SyscallResult::Err(22); // EINVAL
        }
    };

    // Write to userspace
    unsafe {
        (*user_timespec_ptr).tv_sec = tv_sec;
        (*user_timespec_ptr).tv_nsec = tv_nsec;
    }

    SyscallResult::Ok(0)
}

/// PL011 UART IRQ number (SPI 1, which is IRQ 33)
const UART0_IRQ: u32 = 33;

#[inline(always)]
fn interrupted_context_had_irqs_unmasked(frame: *const Aarch64ExceptionFrame) -> bool {
    !frame.is_null() && unsafe { ((*frame).spsr & 0xC0) == 0 }
}

#[inline(always)]
fn dispatch_irq_action(irq_id: u32, frame: *const Aarch64ExceptionFrame) {
    // Handle the interrupt based on ID
    match irq_id {
        // Timer interrupt — virtual (PPI 27) or physical (PPI 30)
        // This is the scheduling timer - calls into scheduler
        irq if irq == crate::arch_impl::aarch64::timer_interrupt::timer_irq() => {
            // Call the timer interrupt handler which handles:
            // - Re-arming the timer
            // - Updating global time
            // - Decrementing time quantum
            // - Setting need_resched flag
            crate::arch_impl::aarch64::timer_interrupt::timer_interrupt_handler(frame);
        }

        // UART0 receive interrupt (SPI 1 = IRQ 33)
        UART0_IRQ => {
            handle_uart_interrupt();
        }

        // SGIs (0-15) - Inter-processor interrupts
        0..=15 => {
            if irq_id == constants::SGI_WAKE {
                crate::syscall::reboot::park_if_halting();
                // Taking the interrupt wakes WFI and reaches the ordinary
                // return-to-user signal check without setting need_resched.
            } else if irq_id == constants::SGI_RESCHEDULE {
                // IPI reschedule: another CPU unblocked a thread and wants us to pick it up
                crate::tracing::record_event(
                    crate::tracing::TraceEventType::SCHED_RESCHED_IPI_RECV,
                    0,
                    irq_id,
                );
                crate::per_cpu_aarch64::set_need_resched(true);
            } else if irq_id == constants::SGI_TIMER_REARM {
                // IPI timer re-arm: another CPU detected our timer is dead
                // and wants us to re-arm it. This fixes Parallels HVF vtimer
                // death where PPI 27 is pending but never delivered — the SGI
                // proves the CPU CAN receive interrupts, so re-arming the
                // timer here should make PPI 27 deliverable again.
                crate::arch_impl::aarch64::timer_interrupt::rearm_timer();
            } else if irq_id == constants::SGI_SLAB_DRAIN {
                crate::memory::kmem::drain_interrupt();
            }
            #[cfg(feature = "boot_tests")]
            if irq_id == constants::SGI_TEST_ACTION {
                crate::memory::slab_fixture::test_sgi();
            }
        }

        // PPIs (16-31) - Private peripheral interrupts (excluding timer)
        // On VMware, we enable both virtual (27) and physical (30) timers
        // to discover which fires. Handle either as a timer interrupt.
        irq @ 16..=31 => {
            if irq == crate::arch_impl::aarch64::timer_interrupt::VIRT_TIMER_IRQ
                || irq == crate::arch_impl::aarch64::timer_interrupt::PHYS_TIMER_IRQ
            {
                crate::arch_impl::aarch64::timer_interrupt::timer_interrupt_handler(frame);
            }
            // Diagnostic: emit raw serial for any unexpected PPI
            if irq != crate::arch_impl::aarch64::timer_interrupt::timer_irq()
                && irq != crate::arch_impl::aarch64::timer_interrupt::VIRT_TIMER_IRQ
                && irq != crate::arch_impl::aarch64::timer_interrupt::PHYS_TIMER_IRQ
            {
                crate::serial_line::Line::new().bytes(&[
                    b'P',
                    b'0' + (irq / 10) as u8,
                    b'0' + (irq % 10) as u8,
                ]);
            }
        }

        // SPIs (32-1019) - Shared peripheral interrupts
        // Note: No logging here - interrupt handlers must be < 1000 cycles
        32..=1019 => {
            // VirtIO input (keyboard) interrupt dispatch
            if let Some(input_irq) = crate::drivers::virtio::input_mmio::get_irq() {
                if irq_id == input_irq {
                    crate::drivers::virtio::input_mmio::handle_interrupt();
                }
            }
            // VirtIO tablet (pointer) interrupt dispatch
            if let Some(tablet_irq) = crate::drivers::virtio::input_mmio::get_tablet_irq() {
                if irq_id == tablet_irq {
                    crate::drivers::virtio::input_mmio::handle_tablet_interrupt();
                }
            }
            // VirtIO network interrupt dispatch
            if let Some(net_irq) = crate::drivers::virtio::net_mmio::get_irq() {
                if irq_id == net_irq {
                    crate::drivers::virtio::net_mmio::handle_interrupt();
                }
            }
            // VirtIO block MMIO interrupt dispatch
            for device_index in 0..crate::drivers::virtio::block_mmio::MAX_BLOCK_DEVICES {
                if let Some(block_irq) = crate::drivers::virtio::block_mmio::get_irq(device_index) {
                    if irq_id == block_irq {
                        crate::drivers::virtio::block_mmio::handle_interrupt(device_index);
                    }
                }
            }
            // VirtIO sound MMIO interrupt dispatch
            if let Some(sound_irq) = crate::drivers::virtio::sound_mmio::get_irq() {
                if irq_id == sound_irq {
                    crate::drivers::virtio::sound_mmio::handle_interrupt();
                }
            }
            // XHCI USB interrupt dispatch
            if let Some(xhci_irq) = crate::drivers::xhci::get_irq() {
                if irq_id == xhci_irq {
                    crate::drivers::xhci::handle_interrupt();
                }
            }
            // GPU core interrupt dispatch (INTx on QEMU, MSI-X on Parallels)
            if let Some(gpu_core_irq) = crate::gpu::irq() {
                if irq_id == gpu_core_irq {
                    crate::gpu::handle_interrupt();
                }
            }
            if let Some(gpu_core_config_irq) = crate::gpu::config_irq() {
                if irq_id == gpu_core_config_irq {
                    crate::gpu::handle_config_interrupt();
                }
            }
            // VirtIO network PCI interrupt dispatch (GICv2m MSI)
            if let Some(net_pci_irq) = crate::drivers::virtio::net_pci::get_irq() {
                if irq_id == net_pci_irq {
                    crate::drivers::virtio::net_pci::handle_interrupt();
                }
            }
            // AHCI storage interrupt dispatch (GICv2m MSI/MSI-X)
            #[cfg(target_arch = "aarch64")]
            if let Some(ahci_irq) = crate::drivers::ahci::get_irq() {
                if irq_id == ahci_irq {
                    crate::drivers::ahci::handle_interrupt();
                }
            }
        }

        // Should not happen - GIC filters invalid IDs (1020+)
        _ => {}
    }
}

/// Charges the current thread's CPU time to system mode while an exception
/// taken from EL0 is handled, and to user mode again when it returns there.
struct KernelTime(*const Aarch64ExceptionFrame);

impl KernelTime {
    fn enter(frame: *const Aarch64ExceptionFrame) -> Self {
        // SAFETY: the assembly entry passes the frame it just saved.
        if crate::per_cpu_aarch64::is_initialized() && unsafe { (*frame).spsr } & 0xF == 0 {
            crate::task::thread::enter_kernel_time();
        }
        KernelTime(frame)
    }
}

impl Drop for KernelTime {
    fn drop(&mut self) {
        // SAFETY: the frame outlives the handler; a redirect rewrote it in place.
        if crate::per_cpu_aarch64::is_initialized() && unsafe { (*self.0).spsr } & 0xF == 0 {
            crate::task::thread::resume_user_time();
        }
    }
}

/// Handle IRQ interrupts
///
/// Called from assembly after saving registers.
/// This is the main IRQ dispatch point for ARM64.
#[no_mangle]
pub extern "C" fn handle_irq(frame: *mut Aarch64ExceptionFrame) {
    // An interrupt inside a preempt-count window resumes at the window's
    // start, decided before anything below reads or saves the frame's ELR
    // (plan section 23.4).
    super::percpu::rewind_preempt_window(frame);
    #[cfg(feature = "profile")]
    let _profile_irq = crate::profile::IrqScope::enter(frame);
    super::irq_mask_account::taken_irq();
    crate::tracing::providers::counters::count_irq();
    let have_percpu = crate::per_cpu_aarch64::is_initialized();

    // An interrupt taken from EL0 is system time until the return to EL0
    // (`check_need_resched_and_switch_arm64`) resumes user time.
    // SAFETY: the assembly entry passes the frame it just saved.
    if have_percpu && unsafe { (*frame).spsr } & 0xF == 0 {
        crate::task::thread::enter_kernel_time();
    }

    // Acknowledge the interrupt from GIC
    if let Some(irq_id) = gic::acknowledge_irq() {
        #[cfg(feature = "profile")]
        crate::profile::calltrace::record(crate::profile::calltrace::IRQ_ID, irq_id, 0);
        if have_percpu {
            // IRQs stay masked until the handler below, so this CPU's row
            // has one writer.
            IRQ_SOURCES.note(
                crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize,
                irq_id as usize,
            );
        }
        if have_percpu {
            crate::per_cpu_aarch64::irq_enter();
        }

        // In effective mode 0 and on GICv2 priority_drop_irq is a no-op.
        // EOIR in deactivate_irq drops priority and deactivates together;
        // uniform priorities keep the handler body non-preemptible by IRQs.
        gic::priority_drop_irq(irq_id);
        unsafe {
            core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        }

        // Nesting requires the early priority drop performed only in split mode.
        // The slab drain edits this CPU's magazines, which an interrupt's
        // hit would also edit, so its handler stays masked (plan 24.3(4)).
        let reopen_nested_irq_window = gic::effective_split_eoi()
            && interrupted_context_had_irqs_unmasked(frame)
            && !gic::is_spi_level_triggered(irq_id)
            && irq_id != super::constants::SGI_SLAB_DRAIN;
        if reopen_nested_irq_window {
            // This interrupt stays active until `deactivate_irq`, so when it is
            // the timer's it holds the next tick off with interrupts enabled.
            super::irq_mask_account::closing_nested();
            unsafe {
                core::arch::asm!("msr daifclr, #3", "isb", options(nomem, nostack));
            }
        }

        dispatch_irq_action(irq_id, frame);

        if reopen_nested_irq_window {
            unsafe {
                core::arch::asm!("msr daifset, #3", "isb", options(nomem, nostack));
            }
            super::irq_mask_account::opened();
        }

        // Mask IRQs before deactivation: a level source may already be
        // asserted again after its handler, including a stalled timer PPI.
        gic::deactivate_irq(irq_id);

        if have_percpu {
            crate::per_cpu_aarch64::irq_exit();
        }

        // Process pending softirqs (deferred work from interrupt handlers)
        // This must happen after EOI but before rescheduling, while still
        // in the IRQ exit path. Network RX processing runs here.
        crate::task::softirqd::do_softirq();

        // Check if we need to reschedule after handling the interrupt
        // This is the ARM64 equivalent of x86's check_need_resched_and_switch
        check_need_resched_on_irq_exit();
    }
}

/// Check if rescheduling is needed and perform context switch if necessary
///
/// This is called at the end of IRQ handling, before returning via ERET.
/// It checks the need_resched flag and performs a context switch if needed.
///
/// Note: This is a simplified version that only handles the scheduling decision.
/// The actual context switch happens when the exception handler returns and
/// the assembly code uses the modified exception frame.
fn check_need_resched_on_irq_exit() {
    // Check if per-CPU data is initialized
    if !crate::per_cpu_aarch64::is_initialized() {
        return;
    }

    // Check if we're still in interrupt context (nested IRQs)
    // Note: Timer interrupt already decremented HARDIRQ count before we get here
    if crate::per_cpu_aarch64::in_interrupt() || crate::per_cpu_aarch64::in_softirq() {
        return;
    }

    // Check if rescheduling is needed (don't clear yet - context_switch does that)
    if !crate::task::scheduler::is_need_resched() {
        return;
    }

    // The actual context switch will be performed by check_need_resched_and_switch_arm64
    // which is called from the exception return path with access to the exception frame.
    // Here we just signal that a reschedule is pending.
    //
    // The flow is:
    // 1. Timer IRQ fires -> timer_interrupt_handler() sets need_resched
    // 2. IRQ handler returns
    // 3. Assembly exception return path calls check_need_resched_and_switch_arm64
    // 4. Context switch happens if needed
    // 5. ERET returns to new thread
}

/// Handle UART receive interrupt
///
/// Read all available bytes from the UART and push to stdin buffer.
/// Echo is handled by the consumer (kernel shell or userspace tty driver).
fn handle_uart_interrupt() {
    use crate::serial_aarch64;

    // Do not consume a UART byte until stdin owns space for it. Contention
    // defers RX until the ring holder releases it; the IRQ does not wait.
    crate::ipc::stdin::receive_serial_from_irq(serial_aarch64::get_received_byte);
}

/// Get exception class name for debugging
#[allow(dead_code)]
fn exception_class_name(ec: u32) -> &'static str {
    match ec {
        exception_class::UNKNOWN => "Unknown",
        exception_class::SVC_AARCH64 => "SVC (syscall)",
        exception_class::INSTRUCTION_ABORT_LOWER => "Instruction abort (lower EL)",
        exception_class::INSTRUCTION_ABORT_SAME => "Instruction abort (same EL)",
        exception_class::DATA_ABORT_LOWER => "Data abort (lower EL)",
        exception_class::DATA_ABORT_SAME => "Data abort (same EL)",
        exception_class::SP_ALIGNMENT => "SP alignment fault",
        exception_class::BRK_AARCH64 => "BRK (breakpoint)",
        _ => "Other",
    }
}

/// The address space a fault taken under TTBR0 resolves in: the faulting
/// thread's own (`memory::address_space::current_for_fault`), read without a
/// lock, when TTBR0's table is its root. A kernel access through any other
/// table is not resolved here.
fn fault_space() -> Option<&'static crate::memory::address_space::AddressSpace> {
    let ttbr0: u64;
    // SAFETY: reading TTBR0_EL1 has no side effects.
    unsafe {
        core::arch::asm!("mrs {}, ttbr0_el1", out(reg) ttbr0, options(nomem, nostack));
    }
    let root = ttbr0 & !0xFFFF_0000_0000_0FFF;
    crate::memory::address_space::current_for_fault().filter(|space| space.root() == root)
}

/// Resolve a fault in a private anonymous, shared-memory or file mapping
/// (`memory::anon_map`, `memory::file_map`) of the faulting thread's address
/// space (`memory::fault::mapping_fault`). Only translation, access-flag and
/// permission faults can be a missing or insufficient entry. The signal of
/// an EL0 access that cannot complete is the caller's to raise.
fn file_mapping_fault(
    far: u64,
    iss: u32,
    access: crate::memory::file_map::Access,
    from_el0: bool,
    regime: &crate::memory::fault::Regime,
) -> crate::memory::file_map::FaultOutcome {
    use crate::memory::file_map::FaultOutcome;
    if !(0x04..=0x0F).contains(&(iss & 0x3F)) {
        return FaultOutcome::NotFile;
    }
    let Some(space) = fault_space() else {
        return FaultOutcome::NotFile;
    };
    // A translation fault (status 0x04 to 0x07) found no valid entry.
    let absent = (0x04..=0x07).contains(&(iss & 0x3F));
    crate::memory::fault::outcome_of(from_el0, crate::memory::fault::mapping_fault(regime, space, far, access, absent, from_el0))
}

/// Grow the faulting process's user stack down to `far`.
///
/// Process startup maps `USER_STACK_SIZE` bytes below
/// `USER_STACK_REGION_START`. A translation fault in the reserved stack
/// window can grow the stack across multiple pages, such as when a function
/// first touches a large local array. `grow_user_stack` applies the same
/// resource limits and VMA overlap check as on x86_64, under the page-table
/// lock with the mapping lock shared. Returns true if the page is now mapped
/// (or the access is to be retried).
fn handle_stack_growth_arm64(far: u64, iss: u32, from_el0: bool, regime: &crate::memory::fault::Regime) -> bool {
    // Translation fault, level 0 to 3: nothing is mapped at `far`.
    if !(0x04..=0x07).contains(&(iss & 0x3F))
        || !crate::memory::layout::is_user_stack_address(far)
    {
        return false;
    }
    let Some(space) = fault_space() else {
        return false;
    };
    crate::memory::fault::retried(from_el0, crate::memory::fault::resolve(regime, space, from_el0, |mapping| {
        let mut tables = space.tables();
        // A fault at or above the bottom: another thread sharing this
        // address space faulted below the same bottom and grew the stack
        // first. The access is retried if its page is mapped now. A fault
        // reads no process row, so RLIMIT_MEMLOCK has no root exemption.
        if crate::process::limits::grow_user_stack(mapping, &mut tables, far, false) {
            Lookup::Resolved
        } else {
            Lookup::Unhandled
        }
    }))
}

/// Handle CoW (Copy-on-Write) page fault for ARM64
///
/// Returns true if the fault was handled (page was copied or made writable)
/// Returns false if this wasn't a CoW fault or couldn't be handled
/// Whether an EL0 data abort at `far` raced a mapping change another CPU made
/// under the address space's locks. A copy-on-write break clears the entry,
/// flushes the other CPUs' translations and maps the new frame
/// (break-before-make), so another thread of the process touching the page in between takes a translation
/// fault. The walk runs holding the mapping lock shared and the page-table
/// lock, which the change holds throughout; when the page now allows the
/// access, the fault was spurious:
/// this CPU's entry for the page is dropped and the access is retried, as
/// Linux does when the entry is valid by the time it looks.
fn el0_fault_raced_mapping(far: u64, iss: u32, regime: &crate::memory::fault::Regime) -> bool {
    let dfsc = iss & 0x3F;
    if !(0x04..=0x07).contains(&dfsc) && !(0x0D..=0x0F).contains(&dfsc) {
        return false;
    }
    let write = (iss >> 6) & 1 == 1;
    let Some(space) = fault_space() else {
        return false;
    };
    // A busy lock is retried: the refault returns to EL0.
    crate::memory::fault::retried(true, crate::memory::fault::resolve(regime, space, true, |_mapping| {
        let _tables = space.tables();
        if el0_entry_allows(far, write) {
            Lookup::Resolved
        } else {
            Lookup::Unhandled
        }
    }))
}

/// Whether TTBR0's tables now map `far` for an EL0 access (a write if
/// `write`); if so, this CPU's translation of the page is dropped. Called with
/// the mapping lock shared and the page-table lock held.
fn el0_entry_allows(far: u64, write: bool) -> bool {
    const HHDM: u64 = 0xFFFF_0000_0000_0000;
    const ADDRESS: u64 = 0x0000_FFFF_FFFF_F000;
    let ttbr0: u64;
    unsafe {
        core::arch::asm!("mrs {}, ttbr0_el1", out(reg) ttbr0, options(nomem, nostack));
    }
    let mut table = ttbr0 & ADDRESS;
    for level in 0..4u64 {
        let index = ((far >> (39 - 9 * level)) & 0x1FF) as usize;
        // SAFETY: `table` is a page-table page of the current address space,
        // reached from TTBR0 through valid table descriptors, and the direct
        // map covers it.
        let entry = unsafe { core::ptr::read_volatile(((HHDM + table) as *const u64).add(index)) };
        // User memory is mapped with pages only: anything but a valid table
        // descriptor above level 3, or a valid page descriptor at it, is a
        // real fault.
        if entry & 0b11 != 0b11 {
            return false;
        }
        if level == 3 {
            let el0_access = entry & (1 << 6) != 0;
            let read_only = entry & (1 << 7) != 0;
            let accessed = entry & (1 << 10) != 0;
            if !el0_access || !accessed || (write && read_only) {
                return false;
            }
            // SAFETY: invalidates this CPU's translations of one page.
            unsafe {
                core::arch::asm!(
                    "dsb nshst",
                    "tlbi vaae1, {page}",
                    "dsb nsh",
                    "isb",
                    page = in(reg) (far >> 12) & ((1 << 44) - 1),
                    options(nostack)
                );
            }
            return true;
        }
        table = entry & ADDRESS;
    }
    false
}

fn handle_cow_fault_arm64(far: u64, iss: u32, from_el0: bool, regime: &crate::memory::fault::Regime) -> bool {
    use crate::memory::cow_stats;

    // Check if this is a CoW fault:
    // - WnR bit (bit 6) = 1 (caused by write)
    // - DFSC (bits 5:0) = 0x0D/0x0E/0x0F (Permission fault at level 1/2/3)
    let is_write = (iss >> 6) & 1 == 1;
    let dfsc = iss & 0x3F;
    let is_permission_fault = dfsc == 0x0D || dfsc == 0x0E || dfsc == 0x0F;

    if !is_write || !is_permission_fault {
        return false;
    }

    // The profiling instrument's stages (empty without the feature).
    let mut lap = cow_stats::Lap::start();

    // Track CoW fault count
    cow_stats::TOTAL_FAULTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);

    // Lock-free trace: CoW fault entry (pid unknown yet, page index from far)
    crate::tracing::providers::process::trace_cow_fault(0, (far >> 12) as u16);

    // The mapping lock shared excludes a fork copying this address space and
    // a protection change; the page-table lock covers the break (E2.8). So
    // the lookup under it skips the copy wait (`leaf_under_mapping_lock`).
    let Some(space) = fault_space() else {
        return false;
    };
    let resolution = crate::memory::fault::resolve(regime, space, from_el0, |_mapping| {
        cow_stats::MANAGER_PATH.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let mut tables = space.tables();
        let Some(page_table) = tables.table.as_deref_mut() else {
            return Lookup::Unhandled;
        };
        lap.lap(cow_stats::work::COW_ENTER);
        let resolved = page_table.resolve_cow_write(far, crate::memory::address_space::current_pid());
        lap.skip();
        if resolved {
            // Entry and leaf lookup both trace this fault. Charge only the successful break.
            crate::task::usage::fault(false);
            Lookup::Resolved
        } else {
            crate::memory::fault::cow_unresolved(page_table, far)
        }
    });
    lap.lap(cow_stats::work::COW_EXIT);
    crate::memory::fault::retried(from_el0, resolution)
}
