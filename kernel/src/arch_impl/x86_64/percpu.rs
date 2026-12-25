//! x86_64 per-CPU data access.
//!
//! Implements the PerCpuOps trait using GS-segment relative addressing.
//! On x86_64, the GS segment base points to the PerCpuData structure,
//! allowing fast access to per-CPU data without locks.
//!
//! This module provides all x86_64-specific per-CPU operations. The kernel's
//! per_cpu.rs module delegates to these functions for architecture-specific
//! operations.
//!
//! Note: This is part of the complete HAL API. Many operations are defined
//! for API completeness (e.g., NMI context, softirq operations).

#![allow(dead_code)] // HAL module - complete API for x86_64 per-CPU operations

use crate::arch_impl::context_count as layout;
use crate::arch_impl::traits::PerCpuOps;
use crate::arch_impl::x86_64::constants::*;
use core::arch::asm;

/// x86_64 per-CPU operations implementation.
pub struct X86PerCpu;

impl PerCpuOps for X86PerCpu {
    #[inline(always)]
    fn cpu_id() -> u64 {
        let id: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) id,
                offset = const PERCPU_CPU_ID_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        id
    }

    #[inline(always)]
    fn current_thread_ptr() -> *mut u8 {
        let ptr: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) ptr,
                offset = const PERCPU_CURRENT_THREAD_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        ptr as *mut u8
    }

    #[inline(always)]
    unsafe fn set_current_thread_ptr(ptr: *mut u8) {
        asm!(
            "mov gs:[{offset}], {}",
            in(reg) ptr as u64,
            offset = const PERCPU_CURRENT_THREAD_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    #[inline(always)]
    fn kernel_stack_top() -> u64 {
        let top: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) top,
                offset = const PERCPU_KERNEL_STACK_TOP_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        top
    }

    /// x86_64 has no per-CPU stack region to police, so this install is
    /// unconditional. `#[track_caller]` matches the trait declaration.
    #[inline(always)]
    #[track_caller]
    unsafe fn set_kernel_stack_top(addr: u64) {
        asm!(
            "mov gs:[{offset}], {}",
            in(reg) addr,
            offset = const PERCPU_KERNEL_STACK_TOP_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    #[inline(always)]
    fn context_count() -> u32 {
        let count: u32;
        // SAFETY: reads this CPU's own word.
        unsafe {
            asm!(
                "mov {:e}, gs:[{offset}]",
                out(reg) count,
                offset = const PERCPU_CONTEXT_COUNT_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        count
    }

    #[inline(always)]
    fn preemption_hold() {
        Self::raise(layout::PREEMPTION_ONE);
    }

    #[inline(always)]
    fn preemption_release() {
        Self::lower(layout::PREEMPTION_ONE);
    }

    #[inline(always)]
    fn deferred_held() -> bool {
        Self::context_count() & (layout::DEFERRED_RUNNING | layout::DEFERRED_HOLD_MASK) != 0
    }

    #[inline(always)]
    fn in_device_irq() -> bool {
        Self::context_count() & layout::INTERRUPT_MASK != 0
    }

    #[inline(always)]
    fn can_schedule() -> bool {
        Self::context_count() == 0
    }
}

// Additional x86-specific per-CPU helpers

impl X86PerCpu {
    /// Add `amount` to this CPU's context count.
    ///
    /// One instruction addressed through GS: an interrupt comes before it or
    /// after it, and a thread switched out around it changes the count of the
    /// CPU it runs on (Intel SDM volume 3, "Interrupt and Exception
    /// Handling": events are taken on instruction boundaries). No other CPU
    /// writes the word, so it needs no LOCK. It is a compiler barrier too, so
    /// the section a hold protects stays inside it.
    #[inline(always)]
    pub fn raise(amount: u32) {
        // SAFETY: changes only this CPU's own word.
        unsafe {
            asm!(
                "add dword ptr gs:[{offset}], {:e}",
                in(reg) amount,
                offset = const PERCPU_CONTEXT_COUNT_OFFSET,
                options(nostack)
            );
        }
    }

    /// Take `amount` off this CPU's context count, as `raise` adds it.
    #[inline(always)]
    pub fn lower(amount: u32) {
        // SAFETY: changes only this CPU's own word.
        unsafe {
            asm!(
                "sub dword ptr gs:[{offset}], {:e}",
                in(reg) amount,
                offset = const PERCPU_CONTEXT_COUNT_OFFSET,
                options(nostack)
            );
        }
    }

    /// Close the return window: this CPU abandons the return that opened it.
    ///
    /// # Safety
    ///
    /// The return that opened the window must not go on.
    #[inline(always)]
    pub unsafe fn clear_return_guard() {
        asm!(
            "and dword ptr gs:[{offset}], {keep:e}",
            keep = in(reg) !layout::RETURN_WINDOW,
            offset = const PERCPU_CONTEXT_COUNT_OFFSET,
            options(nostack)
        );
    }

    /// Whether this CPU has been asked to reschedule.
    #[inline(always)]
    pub fn resched_wanted() -> bool {
        let wanted: u8;
        // SAFETY: reads this CPU's own byte.
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg_byte) wanted,
                offset = const PERCPU_RESCHED_WANTED_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        wanted != 0
    }

    /// Ask this CPU to reschedule, or withdraw the request.
    #[inline(always)]
    pub fn set_resched_wanted(wanted: bool) {
        // SAFETY: writes this CPU's own byte.
        unsafe {
            asm!(
                "mov gs:[{offset}], {}",
                in(reg_byte) wanted as u8,
                offset = const PERCPU_RESCHED_WANTED_OFFSET,
                options(nostack, preserves_flags)
            );
        }
    }

    /// The deferred work posted on this CPU, a bit for each kind.
    #[inline(always)]
    pub fn deferred_pending() -> u32 {
        let pending: u32;
        // SAFETY: reads this CPU's own word.
        unsafe {
            asm!(
                "mov {:e}, gs:[{offset}]",
                out(reg) pending,
                offset = const PERCPU_DEFERRED_PENDING_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        pending
    }

    /// Add `bits` to the deferred work posted on this CPU, in one instruction
    /// as `raise` does.
    #[inline(always)]
    pub fn post_deferred(bits: u32) {
        // SAFETY: changes only this CPU's own word.
        unsafe {
            asm!(
                "or dword ptr gs:[{offset}], {:e}",
                in(reg) bits,
                offset = const PERCPU_DEFERRED_PENDING_OFFSET,
                options(nostack)
            );
        }
    }

    /// Remove `bits` from the deferred work posted on this CPU.
    #[inline(always)]
    pub fn clear_deferred(bits: u32) {
        // SAFETY: changes only this CPU's own word.
        unsafe {
            asm!(
                "and dword ptr gs:[{offset}], {:e}",
                in(reg) !bits,
                offset = const PERCPU_DEFERRED_PENDING_OFFSET,
                options(nostack)
            );
        }
    }

    /// Get the next_cr3 value (for context switching).
    #[inline(always)]
    pub fn next_cr3() -> u64 {
        let cr3: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) cr3,
                offset = const PERCPU_NEXT_CR3_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        cr3
    }

    /// Set the next_cr3 value.
    #[inline(always)]
    pub unsafe fn set_next_cr3(cr3: u64) {
        asm!(
            "mov gs:[{offset}], {}",
            in(reg) cr3,
            offset = const PERCPU_NEXT_CR3_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    /// Get the saved process CR3.
    #[inline(always)]
    pub fn saved_process_cr3() -> u64 {
        let cr3: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) cr3,
                offset = const PERCPU_SAVED_PROCESS_CR3_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        cr3
    }

    /// Set the saved process CR3.
    #[inline(always)]
    pub unsafe fn set_saved_process_cr3(cr3: u64) {
        asm!(
            "mov gs:[{offset}], {}",
            in(reg) cr3,
            offset = const PERCPU_SAVED_PROCESS_CR3_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    /// Get the kernel CR3.
    #[inline(always)]
    pub fn kernel_cr3() -> u64 {
        let cr3: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) cr3,
                offset = const PERCPU_KERNEL_CR3_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        cr3
    }

    /// Get the idle thread pointer.
    #[inline(always)]
    pub fn idle_thread_ptr() -> *mut u8 {
        let ptr: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) ptr,
                offset = const PERCPU_IDLE_THREAD_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        ptr as *mut u8
    }

    /// Set the idle thread pointer.
    #[inline(always)]
    pub unsafe fn set_idle_thread_ptr(ptr: *mut u8) {
        asm!(
            "mov gs:[{offset}], {}",
            in(reg) ptr as u64,
            offset = const PERCPU_IDLE_THREAD_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    /// Get the TSS pointer.
    #[inline(always)]
    pub fn tss_ptr() -> *mut u8 {
        let ptr: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) ptr,
                offset = const PERCPU_TSS_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        ptr as *mut u8
    }

    /// Set the TSS pointer.
    #[inline(always)]
    pub unsafe fn set_tss_ptr(ptr: *mut u8) {
        asm!(
            "mov gs:[{offset}], {}",
            in(reg) ptr as u64,
            offset = const PERCPU_TSS_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    /// Get the user RSP scratch value.
    #[inline(always)]
    pub fn user_rsp_scratch() -> u64 {
        let rsp: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) rsp,
                offset = const PERCPU_USER_RSP_SCRATCH_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        rsp
    }

    /// Set the user RSP scratch value.
    #[inline(always)]
    pub unsafe fn set_user_rsp_scratch(rsp: u64) {
        asm!(
            "mov gs:[{offset}], {}",
            in(reg) rsp,
            offset = const PERCPU_USER_RSP_SCRATCH_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    /// Get exception cleanup context flag.
    #[inline(always)]
    pub fn exception_cleanup_context() -> bool {
        let val: u8;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg_byte) val,
                offset = const PERCPU_EXCEPTION_CLEANUP_CONTEXT_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        val != 0
    }

    /// Set exception cleanup context flag.
    #[inline(always)]
    pub unsafe fn set_exception_cleanup_context(value: bool) {
        let val: u8 = if value { 1 } else { 0 };
        asm!(
            "mov gs:[{offset}], {}",
            in(reg_byte) val,
            offset = const PERCPU_EXCEPTION_CLEANUP_CONTEXT_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    // ========================================================================
    // Dispatch mark (#772)
    // ========================================================================
    //
    // Five GS-relative words recording the resume frame the most recent
    // completed dispatch installed on this CPU, plus the park count the
    // dispatched thread carried at that moment. Read and written from the
    // interrupt-return path, so the 7 accessors below are plain loads and
    // stores: no lock, no allocation, no formatting.

    /// Read the dispatch mark's state word.
    ///
    /// Callers read this first: on `DISPATCH_MARK_INVALID` the remaining four
    /// words -- tid, RIP, RSP and the park count -- need not be read at all.
    #[inline(always)]
    pub fn dispatch_mark_state() -> u64 {
        let state: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) state,
                offset = const PERCPU_DISPATCH_MARK_STATE_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        state
    }

    /// Read the dispatched thread id recorded in the dispatch mark.
    #[inline(always)]
    pub fn dispatch_mark_tid() -> u64 {
        let tid: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) tid,
                offset = const PERCPU_DISPATCH_MARK_TID_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        tid
    }

    /// Read the resume RIP recorded in the dispatch mark.
    #[inline(always)]
    pub fn dispatch_mark_rip() -> u64 {
        let rip: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) rip,
                offset = const PERCPU_DISPATCH_MARK_RIP_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        rip
    }

    /// Read the resume RSP recorded in the dispatch mark.
    #[inline(always)]
    pub fn dispatch_mark_rsp() -> u64 {
        let rsp: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) rsp,
                offset = const PERCPU_DISPATCH_MARK_RSP_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        rsp
    }

    /// Read the park count recorded in the dispatch mark.
    #[inline(always)]
    pub fn dispatch_mark_wait_iters() -> u64 {
        let iters: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) iters,
                offset = const PERCPU_DISPATCH_MARK_WAIT_ITERS_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        iters
    }

    /// Record a dispatch mark.
    ///
    /// The state word is written LAST, in a separate `asm!` block, so a reader
    /// that sees `DISPATCH_MARK_VALID` sees the tid/RIP/RSP that belong to it.
    /// No explicit fence is emitted for that ordering, and 2 mechanisms make
    /// one unnecessary here: an
    /// `asm!` block without `nomem`/`readonly` is treated as arbitrarily
    /// reading and writing memory, so the compiler cannot hoist the state
    /// store above the four data stores, and x86-64's store ordering keeps
    /// them in program order for the only reader there is -- a later interrupt
    /// on this same CPU. (An SMP reader of another CPU's mark would need a
    /// real release store; 0 sites read a foreign CPU's mark today, and the
    /// data is GS-relative, which is per-CPU by construction.)
    #[inline(always)]
    pub unsafe fn set_dispatch_mark(tid: u64, rip: u64, rsp: u64, wait_iters: u64) {
        asm!(
            "mov gs:[{rip_off}], {rip}",
            "mov gs:[{rsp_off}], {rsp}",
            "mov gs:[{tid_off}], {tid}",
            "mov gs:[{iters_off}], {iters}",
            rip = in(reg) rip,
            rsp = in(reg) rsp,
            tid = in(reg) tid,
            iters = in(reg) wait_iters,
            rip_off = const PERCPU_DISPATCH_MARK_RIP_OFFSET,
            rsp_off = const PERCPU_DISPATCH_MARK_RSP_OFFSET,
            tid_off = const PERCPU_DISPATCH_MARK_TID_OFFSET,
            iters_off = const PERCPU_DISPATCH_MARK_WAIT_ITERS_OFFSET,
            options(nostack, preserves_flags)
        );
        Self::set_dispatch_mark_state(DISPATCH_MARK_VALID);
    }

    /// Overwrite the dispatch mark's state word.
    #[inline(always)]
    pub unsafe fn set_dispatch_mark_state(state: u64) {
        asm!(
            "mov gs:[{offset}], {}",
            in(reg) state,
            offset = const PERCPU_DISPATCH_MARK_STATE_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    /// This CPU's remaining scheduler quantum, in ticks.
    #[inline(always)]
    pub fn quantum() -> u32 {
        let quantum: u32;
        unsafe {
            asm!(
                "mov {:e}, gs:[{offset}]",
                out(reg) quantum,
                offset = const PERCPU_QUANTUM_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        quantum
    }

    /// Set this CPU's remaining scheduler quantum.
    #[inline(always)]
    pub unsafe fn set_quantum(quantum: u32) {
        asm!(
            "mov gs:[{offset}], {:e}",
            in(reg) quantum,
            offset = const PERCPU_QUANTUM_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    /// The global tick count at which this CPU last charged its quantum.
    #[inline(always)]
    pub fn quantum_tick() -> u64 {
        let tick: u64;
        unsafe {
            asm!(
                "mov {}, gs:[{offset}]",
                out(reg) tick,
                offset = const PERCPU_QUANTUM_TICK_OFFSET,
                options(nostack, preserves_flags, readonly)
            );
        }
        tick
    }

    /// Set the global tick count at which this CPU last charged its quantum.
    #[inline(always)]
    pub unsafe fn set_quantum_tick(tick: u64) {
        asm!(
            "mov gs:[{offset}], {}",
            in(reg) tick,
            offset = const PERCPU_QUANTUM_TICK_OFFSET,
            options(nostack, preserves_flags)
        );
    }

    /// Set the kernel CR3 in per-CPU data.
    #[inline(always)]
    pub unsafe fn set_kernel_cr3(cr3: u64) {
        asm!(
            "mov gs:[{offset}], {}",
            in(reg) cr3,
            offset = const PERCPU_KERNEL_CR3_OFFSET,
            options(nostack, preserves_flags)
        );
    }
}

// GS base register operations (x86_64-specific)

/// Read the current GS_BASE MSR value.
#[inline(always)]
pub fn read_gs_base() -> u64 {
    let base: u64;
    unsafe {
        asm!(
            "rdgsbase {}",
            out(reg) base,
            options(nostack, preserves_flags)
        );
    }
    base
}

/// Write a new value to the GS_BASE MSR.
///
/// # Safety
/// The caller must ensure the address points to valid per-CPU data.
#[inline(always)]
pub unsafe fn write_gs_base(addr: u64) {
    asm!(
        "wrgsbase {}",
        in(reg) addr,
        options(nostack, preserves_flags)
    );
}

/// Read the KERNEL_GS_BASE MSR (for SWAPGS).
#[inline(always)]
pub fn read_kernel_gs_base() -> u64 {
    // KERNEL_GS_BASE MSR = 0xC0000102
    const KERNEL_GS_BASE_MSR: u32 = 0xC0000102;
    let low: u32;
    let high: u32;
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") KERNEL_GS_BASE_MSR,
            out("eax") low,
            out("edx") high,
            options(nostack, preserves_flags)
        );
    }
    ((high as u64) << 32) | (low as u64)
}

/// Write to the KERNEL_GS_BASE MSR (for SWAPGS).
///
/// # Safety
/// The caller must ensure the address points to valid per-CPU data.
#[inline(always)]
pub unsafe fn write_kernel_gs_base(addr: u64) {
    // KERNEL_GS_BASE MSR = 0xC0000102
    const KERNEL_GS_BASE_MSR: u32 = 0xC0000102;
    let low = (addr & 0xFFFF_FFFF) as u32;
    let high = (addr >> 32) as u32;
    asm!(
        "wrmsr",
        in("ecx") KERNEL_GS_BASE_MSR,
        in("eax") low,
        in("edx") high,
        options(nostack, preserves_flags)
    );
}

/// Alternative: use x86_64 crate for GS base (fallback if RDGSBASE/WRGSBASE not available).
/// This module is compiled only when the feature for CPU instructions is available.
pub mod msr {
    use super::*;

    /// Read GS_BASE via MSR.
    #[inline(always)]
    pub fn read_gs_base_msr() -> u64 {
        const GS_BASE_MSR: u32 = 0xC0000101;
        let low: u32;
        let high: u32;
        unsafe {
            asm!(
                "rdmsr",
                in("ecx") GS_BASE_MSR,
                out("eax") low,
                out("edx") high,
                options(nostack, preserves_flags)
            );
        }
        ((high as u64) << 32) | (low as u64)
    }

    /// Write GS_BASE via MSR.
    #[inline(always)]
    pub unsafe fn write_gs_base_msr(addr: u64) {
        const GS_BASE_MSR: u32 = 0xC0000101;
        let low = (addr & 0xFFFF_FFFF) as u32;
        let high = (addr >> 32) as u32;
        asm!(
            "wrmsr",
            in("ecx") GS_BASE_MSR,
            in("eax") low,
            in("edx") high,
            options(nostack, preserves_flags)
        );
    }
}

// Implement the trait for the type alias
impl X86PerCpu {
    /// Get preempt count from the trait.
    #[inline(always)]
    pub fn context_count() -> u32 {
        <Self as PerCpuOps>::context_count()
    }
}
