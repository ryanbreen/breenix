/*
 * ARM64 Syscall Entry Assembly for Breenix
 *
 * This file provides the syscall entry and exit paths for ARM64.
 * ARM64 uses SVC #0 to trigger synchronous exceptions for syscalls.
 *
 * ARM64 syscall convention (Linux compatible):
 *   X8  = syscall number
 *   X0-X5 = arguments (6 args max)
 *   X0  = return value (or negative errno on error)
 *
 * Key differences from x86_64:
 *   - No PUSH/POP - use STP/LDP pairs
 *   - No CR3 - use TTBR0_EL1 for user page table, TTBR1_EL1 for kernel
 *   - No GS segment - use TPIDR_EL1 for per-CPU data
 *   - ERET instead of IRETQ
 *   - SP_EL0 holds user stack, SP_EL1 holds kernel stack
 *
 * Frame layout matches Aarch64ExceptionFrame in exception_frame.rs:
 *   [sp, #0]   = x0
 *   [sp, #8]   = x1
 *   ...
 *   [sp, #232] = x29 (frame pointer)
 *   [sp, #240] = x30 (link register)
 *   [sp, #248] = ELR_EL1 (return address)
 *   [sp, #256] = SPSR_EL1 (saved program status)
 *   Total: 264 bytes (33 * 8), rounded to 272 for 16-byte alignment
 */

.section .text.syscall
.balign 4
.global syscall_entry_from_el0
.global check_signals_on_syscall_return

/* External Rust functions */
.extern rust_syscall_handler_aarch64
.extern check_need_resched_and_switch_arm64
.extern aarch64_complete_exception_switch
.extern aarch64_resume_user_time
.extern trace_eret_to_el0

.equ KERNEL_VIRT_BASE, 0xFFFF000000000000
.equ PERCPU_ERET_GUARD_ELR, 120
.equ PERCPU_ERET_GUARD_SPSR, 128
.equ PERCPU_ERET_GUARD_SOURCE, 136
.equ PERCPU_ERET_GUARD_X29, 152
.equ PERCPU_ERET_GUARD_X30, 160
.equ PERCPU_ERET_GUARD_SP, 168
.equ PERCPU_ERET_GUARD_COUNT, 176
.equ PERCPU_IDLE_STACK_TOP, 184

/*
 * Syscall entry point from EL0 (userspace)
 *
 * This is called when userspace executes SVC #0.
 * On entry:
 *   - CPU is at EL1 (switched by exception)
 *   - SP is SP_EL1 (kernel stack, if configured)
 *   - User SP is in SP_EL0
 *   - ELR_EL1 = return address (instruction after SVC)
 *   - SPSR_EL1 = saved PSTATE
 *   - ESR_EL1 = exception syndrome (EC=0x15 for SVC from AArch64)
 *   - X0-X7 contain syscall arguments and number
 *
 * Note: This is a separate entry point from the generic exception handler
 * to allow syscall-specific optimizations (no ESR/FAR needed).
 */
syscall_entry_from_el0:
    /*
     * CRITICAL: Disable interrupts immediately to prevent races
     * during register save sequence. Timer interrupts at 1000 Hz
     * could corrupt partially-saved state.
     */
    msr daifset, #0x3       /* Mask IRQ + FIQ (bits 1,0) */

    /*
     * Switch to kernel stack if not already on it.
     * ARM64 uses SP_EL1 for kernel exceptions, but we need to
     * ensure we're using a proper kernel stack for this thread.
     *
     * CRITICAL: We must save x9/x10 BEFORE using them as scratch
     * for the per-CPU lookup. Otherwise userspace gets kernel
     * addresses leaked into x9/x10 on syscall return.
     *
     * Strategy: temporarily push x9/x10 to the current SP_EL1 stack,
     * do the per-CPU lookup, then either:
     *   - No switch: pop x9/x10 and save normally
     *   - Switch: copy stashed x9/x10 from old stack into new frame
     */
    stp x9, x10, [sp, #-16]!    /* Stash user x9/x10 on current stack */

    mrs x9, tpidr_el1            /* x9 = per-CPU base */
    cbz x9, .Lno_stack_switch
    ldr x10, [x9, #16]          /* x10 = kernel_stack_top */
    cbz x10, .Lno_stack_switch

    /*
     * Stack switch needed: x10 = new kernel stack top.
     * User x9/x10 are stashed at [sp] on the OLD stack.
     * Save old SP so we can copy them into the new frame.
     */
    mov x9, sp                   /* x9 = old SP (stash location) */
    mov sp, x10                  /* Switch to per-CPU kernel stack */
    sub sp, sp, #272             /* Allocate exception frame */

    /* Copy real user x9/x10 from old stack stash into frame */
    ldr x10, [x9]               /* x10 = user x9 */
    str x10, [sp, #72]          /* frame.x9 = user x9 */
    ldr x10, [x9, #8]           /* x10 = user x10 */
    str x10, [sp, #80]          /* frame.x10 = user x10 */
    /* x8, x11 were NOT clobbered in this path */
    str x8, [sp, #64]           /* frame.x8 = syscall number */
    str x11, [sp, #88]          /* frame.x11 = user x11 */
    b .Lsave_common

.Lno_stack_switch:
    /*
     * No stack switch needed. Pop stashed x9/x10 (restoring
     * their real user values) and save normally.
     */
    ldp x9, x10, [sp], #16      /* Pop user x9/x10 from stash */
    sub sp, sp, #272             /* Allocate exception frame */
    stp x8, x9, [sp, #64]       /* frame.x8 = syscall number, frame.x9 */
    stp x10, x11, [sp, #80]     /* frame.x10, frame.x11 */

.Lsave_common:
    /*
     * Save all other general-purpose registers.
     * x8-x11 are already saved by the path-specific code above.
     * All other registers are unclobbered in both paths.
     */
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    /* x8-x11 already saved above */
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]    /* x29 = frame pointer */

    /* Save x30 (link register) and ELR_EL1 (return address) */
    mrs x10, elr_el1
    stp x30, x10, [sp, #240]

    /* Save SPSR_EL1 (saved program status) */
    mrs x10, spsr_el1
    str x10, [sp, #256]

    /*
     * Save user stack pointer (SP_EL0) to per-CPU scratch area.
     * This allows proper restoration even if context switch occurs.
     */
    mrs x9, tpidr_el1
    cbz x9, .Lskip_sp_save
    mrs x10, sp_el0
    str x10, [x9, #40]          /* user_rsp_scratch offset = 40 */
.Lskip_sp_save:

    /*
     * CRITICAL: Save process TTBR0_EL1 before any potential page table switch.
     * This mirrors x86_64's CR3 save for process page table tracking.
     */
    mrs x9, tpidr_el1
    cbz x9, .Lskip_ttbr_save
    mrs x10, ttbr0_el1
    str x10, [x9, #80]          /* saved_process_cr3 offset = 80 */
.Lskip_ttbr_save:

    /*
     * Clear PREEMPT_ACTIVE flag at syscall entry.
     * This flag is set during syscall return to prevent context switches
     * from saving kernel register values as userspace context.
     *
     * preempt_count is at offset 32, PREEMPT_ACTIVE = 0x10000000 (bit 28)
     */
    mrs x9, tpidr_el1
    cbz x9, .Lskip_preempt_clear
    ldr w10, [x9, #32]
    bic w10, w10, #0x10000000   /* Clear bit 28 */
    str w10, [x9, #32]
.Lskip_preempt_clear:

    /*
     * Re-enable interrupts now that the exception frame is fully saved
     * and per-CPU state is consistent. The Rust syscall handler runs
     * with IRQs enabled, matching Linux's design where syscalls use
     * preempt_count (not DAIF) for preemption control. This allows
     * device ISRs (e.g., AHCI SPI 34) to fire during disk I/O syscalls.
     *
     * Safety: the deferred-requeue mechanism handles timer interrupts
     * that fire during the syscall (from_el0=false). When preempt_count>0
     * (lock held), check_need_resched_and_switch_arm64 processes any
     * pending deferred requeue but skips the full context switch, leaving
     * new threads in the ready queue for the next scheduling point.
     * PREEMPT_ACTIVE is set AFTER check_need_resched_and_switch_arm64
     * returns (not before), so the deferred requeue is never skipped.
     */
    msr daifclr, #0x3       /* Unmask IRQ + FIQ */

    /*
     * Call the Rust syscall handler.
     * Argument: x0 = pointer to exception frame
     */
    mov x0, sp
    bl rust_syscall_handler_aarch64

    /*
     * After syscall handler returns, check for rescheduling.
     * The return value is already set in frame->x0 by the handler.
     */

    /* Disable interrupts for scheduling decision and register restoration */
    msr daifset, #0x3           /* Mask IRQ + FIQ */

    /*
     * Pre-set user_rsp_scratch = sp + 272 (the return SP if no context switch).
     * If a context switch occurs, the Rust code will overwrite this with the
     * new thread's SP. This mirrors the IRQ handler's approach in boot.S.
     * PERCPU_USER_RSP_SCRATCH_OFFSET = 40
     */
    mrs x9, tpidr_el1
    cbz x9, .Lskip_rsp_scratch_set
    add x10, sp, #272
    str x10, [x9, #40]

.Lskip_rsp_scratch_set:

    /*
     * Check if rescheduling is needed before returning to userspace.
     * Pass frame pointer for potential context switch.
     * CRITICAL: Set from_el0=true (x1=1) explicitly. Without this, x1 contains
     * whatever value rust_syscall_handler_aarch64 left (undefined by ABI), causing
     * the context switch code to incorrectly treat this as a kernel-mode return.
     *
     * NOTE: PREEMPT_ACTIVE is NOT set before this call. The Rust function
     * must run with full scheduling capability — including deferred requeue
     * processing — to prevent threads from being permanently lost. Setting
     * PREEMPT_ACTIVE before this call caused the function to return early
     * at the PREEMPT_ACTIVE check, skipping deferred requeue processing.
     * This left threads orphaned in the DEFERRED_REQUEUE slot, causing a
     * system hang where forked child processes were never dispatched.
     */
    mov x0, sp
    mov x1, #1
    bl check_need_resched_and_switch_arm64

    /*
     * After a context switch x0 is the dispatched frame, staged on this CPU's
     * scheduler stack. Restore from the copy: once SP is off the old thread's
     * kernel stack, clear the mark that holds another CPU off the old thread,
     * which the switch has already requeued (#1785). The call is one store,
     * with no lock. x0 == 0 leaves SP on the frame this syscall pushed.
     */
    cbz x0, .Lsvc_frame_ready
    mov sp, x0
    bl aarch64_complete_exception_switch
.Lsvc_frame_ready:

    /*
     * Set PREEMPT_ACTIVE to protect register restoration sequence.
     * This prevents timer interrupts from attempting context switch
     * while we have mixed kernel/user state during register restore + ERET.
     */
    mrs x9, tpidr_el1
    cbz x9, .Lskip_preempt_set
    ldr w10, [x9, #32]
    orr w10, w10, #0x10000000   /* Set bit 28 */
    str w10, [x9, #32]
.Lskip_preempt_set:

    /*
     * Restore registers from exception frame.
     *
     * Read ELR/SPSR from the exception frame (written by dispatch function
     * if a context switch occurred, and then staged off the old thread's
     * kernel stack above).
     *
     * Order:
     * 1. Do TTBR0 switch using x0/x1 as scratch (nothing is restored yet)
     * 2. Start user CPU time for a return to EL0 (aarch64_resume_user_time)
     * 3. Restore system registers (SPSR, ELR) from frame
     * 4. Restore x2-x30 from frame (skip x0/x1 for now)
     * 5. Restore x0/x1 from frame (still valid - frame not deallocated)
     * 6. Deallocate frame and ERET
     */

    /* Read ELR from exception frame */
    ldr x10, [sp, #248]      /* x10 = frame.elr */

    /* Admit EL1 and EL0 resume PCs through their shared window predicates. */
    ldr x1, [sp, #256]          /* x1 = frame.spsr */
    and x9, x1, #0xF            /* x9 = M[3:0] */
    cbz x9, .Lsvc_el0_check
    RESUME_PC_EL1_OK x10, x9, x2, x3, .Lsvc_elr_ok
    b .Lsvc_el1_refuse

.Lsvc_el0_check:
    RESUME_PC_EL0_OK x10, x9, .Lsvc_elr_ok

.Lsvc_el0_refuse:
    mrs x9, tpidr_el1
    cbz x9, .Lsvc_el0_guard_recorded
    RESUME_PC_RECORD x9, sp, x10, x1, 19, x2, x3
.Lsvc_el0_guard_recorded:
    adrp x10, aarch64_resume_pc_refused_el0
    add x10, x10, :lo12:aarch64_resume_pc_refused_el0
    mov x1, #0x5
    str x1, [sp, #256]       /* frame.spsr = 0x5 (EL1h) */
    str x10, [sp, #248]      /* frame.elr = EL0 refusal trampoline */
    b .Lsvc_elr_ok

.Lsvc_el1_refuse:
    /* Branch-only record, published by writing source last. No UART/I/O. */
    mrs x9, tpidr_el1
    cbz x9, .Lsvc_el1_guard_recorded
    RESUME_PC_RECORD x9, sp, x10, x1, 3, x2, x3
.Lsvc_el1_guard_recorded:
    /* Redirect to idle on the CPU-owned idle stack, not a reclaimable stack. */
    adrp x10, idle_loop_arm64
    add x10, x10, :lo12:idle_loop_arm64
    mov x1, #0x5
    str x1, [sp, #256]       /* frame.spsr = 0x5 (EL1h) */
    str x10, [sp, #248]      /* frame.elr = idle_loop_arm64 */
.Lsvc_elr_ok:
    /*
     * Check if TTBR0 switch is needed (for context switch).
     * Read next_cr3 from per-CPU data at offset 64.
     * Every register is restored from the frame below, so x0/x1 are scratch.
     */
    mrs x0, tpidr_el1
    cbz x0, .Lno_ttbr_switch

    ldr x1, [x0, #64]           /* next_cr3 offset = 64 */
    cbz x1, .Lrestore_saved_ttbr

    /* Clear next_cr3 BEFORE switching (avoid accessing after switch) */
    str xzr, [x0, #64]

    /* Perform the TTBR0 switch. Both shadow words hold roots bound to their
     * address space's ASID on this CPU (ttbr0.rs, bind_process_root), which
     * took any rollover flush, so a switch needs no TLB invalidation. */
    dsb ishst
    msr ttbr0_el1, x1
    isb
    b .Lafter_ttbr_check

.Lrestore_saved_ttbr:
    /* No context switch - restore original process TTBR0 */
    ldr x1, [x0, #80]           /* saved_process_cr3 offset = 80 */
    cbz x1, .Lafter_ttbr_check
    /* An unchanged root needs no install. PTE mutations invalidate their
     * translations at the mutation site. */
    mrs x0, ttbr0_el1
    cmp x0, x1
    b.eq .Lafter_ttbr_check
    dsb ishst
    msr ttbr0_el1, x1
    isb

.Lafter_ttbr_check:
.Lno_ttbr_switch:

    /*
     * A frame returning to EL0 starts its thread's user CPU time here, after
     * the TTBR0 install and TLB invalidation above: they are system time.
     * The call clobbers caller-saved registers, all restored below.
     */
    mov x0, sp
    bl aarch64_resume_user_time
    ldr x10, [sp, #248]      /* x10 = frame.elr, admitted above */
    msr elr_el1, x10

    /* Read SPSR from exception frame */
    ldr x10, [sp, #256]      /* x10 = frame.spsr */
    bic x10, x10, #0xC0      /* Clear DAIF.I+F bits — prevent IRQ/FIQ death */
    msr spsr_el1, x10

    /* Restore x30 (link register) */
    ldr x30, [sp, #240]

    /* Restore x28, x29 */
    ldp x28, x29, [sp, #224]

    /* Restore x26, x27 */
    ldp x26, x27, [sp, #208]

    /* Restore x24, x25 */
    ldp x24, x25, [sp, #192]

    /* Restore x22, x23 */
    ldp x22, x23, [sp, #176]

    /* Restore x20, x21 */
    ldp x20, x21, [sp, #160]

    /* Restore x18, x19 */
    ldp x18, x19, [sp, #144]

    /* Restore x16, x17 */
    ldp x16, x17, [sp, #128]

    /* Restore x14, x15 */
    ldp x14, x15, [sp, #112]

    /* Restore x12, x13 */
    ldp x12, x13, [sp, #96]

    /* Restore x10, x11 */
    ldp x10, x11, [sp, #80]

    /* Restore x8, x9 */
    ldp x8, x9, [sp, #64]

    /* Restore x6, x7 */
    ldp x6, x7, [sp, #48]

    /* Restore x4, x5 */
    ldp x4, x5, [sp, #32]

    /* Restore x2, x3 - skip x0/x1 for now */
    ldp x2, x3, [sp, #16]

    /*
     * Clear PREEMPT_ACTIVE before restoring x0/x1.
     * Use x0/x1 as scratch (they haven't been restored yet).
     * Must clear BEFORE ERET so next IRQ can do context switches.
     */
    mrs x0, tpidr_el1
    cbz x0, .Lskip_preempt_final_clear
    ldr w1, [x0, #32]
    bic w1, w1, #0x10000000   /* Clear bit 28 */
    str w1, [x0, #32]
.Lskip_preempt_final_clear:

    /*
     * Restore x0/x1 and switch SP for ERET.
     *
     * Challenge: we need to set SP = user_rsp_scratch AND restore x0/x1
     * from the frame, but after changing SP the frame may not be addressable
     * (if a context switch moved us to a different kernel stack).
     *
     * Solution: save frame.x0 to per-CPU scratch (offset 96), restore x1
     * from the frame, switch SP, then restore x0 from per-CPU scratch.
     *
     * x0 = tpidr_el1 from PREEMPT_ACTIVE clear above.
     */

    /* Save frame.x0 to per-CPU ERET scratch */
    ldr x1, [sp, #0]           /* x1 = frame.x0 */
    str x1, [x0, #96]          /* percpu.eret_scratch = frame.x0 */

    /* Restore x1 from frame (final value) */
    ldr x1, [sp, #8]           /* x1 = frame.x1 */

    /* Set SP from user_rsp_scratch */
    ldr x0, [x0, #40]          /* x0 = user_rsp_scratch */
    mov sp, x0                  /* SP = correct kernel stack top */

    /* Restore x0 from per-CPU ERET scratch */
    mrs x0, tpidr_el1
    ldr x0, [x0, #96]          /* x0 = saved frame.x0 */

    /*
     * RESUME_PC_ERET_ADMITTED: frame.elr reached ELR_EL1 through the
     * RESUME_PC_EL1_OK / RESUME_PC_EL0_OK arms of this path, whose refusal
     * arm publishes a RESUME_PC_RECORD and redirects.
     */
    eret

    /* Should never reach here - debug marker */
    mov x0, #0xDEAD
    b .
