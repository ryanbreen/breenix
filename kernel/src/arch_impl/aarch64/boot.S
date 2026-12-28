/*
 * ARM64 Boot Code for Breenix
 *
 * This is the entry point for the ARM64 kernel. It:
 * 1. Sets up the initial stack
 * 2. Zeros the BSS section
 * 3. Drops from EL2 to EL1 if needed
 * 4. Jumps to Rust kernel_main
 *
 * Entry conditions (from UEFI or bootloader):
 * - Running at EL2 or EL1
 * - MMU may be on (from firmware) or off
 * - Interrupts disabled
 */

.section .text.boot
.global _start

// High-half kernel base (must match linker.ld)
.equ KERNEL_VIRT_BASE, 0xFFFF000000000000
// The per-CPU context count (arch_impl/context_count.rs). Bit 31 is the return
// window: this CPU is loading a return's registers, and an exception taken
// meanwhile leaves that return's saved stack pointer alone.
.equ PERCPU_CONTEXT_COUNT, 32
.equ RETURN_WINDOW_BIT, 31
.equ RETURN_WINDOW, 0x80000000
.equ PERCPU_ERET_GUARD_ELR, 120
.equ PERCPU_ERET_GUARD_SPSR, 128
.equ PERCPU_ERET_GUARD_SOURCE, 136
.equ PERCPU_ERET_GUARD_X29, 152
.equ PERCPU_ERET_GUARD_X30, 160
.equ PERCPU_ERET_GUARD_SP, 168
.equ PERCPU_ERET_GUARD_COUNT, 176
.equ PERCPU_IDLE_STACK_TOP, 184

// Descriptor bits
.equ DESC_VALID,        (1 << 0)
.equ DESC_BLOCK,        (1 << 0)       // 0b01 for L1 block
.equ DESC_TABLE,        (1 << 0) | (1 << 1) // 0b11
.equ DESC_AF,           (1 << 10)
// nG: TTBR0 identity blocks are tagged with the kernel ASID (0), so no user
// ASID matches them; the kernel root stays in TTBR0 while CPUs idle and the
// switch back to a user root does not invalidate the TLB. TTBR1 stays global.
.equ DESC_NG,           (1 << 11)
.equ DESC_SH_INNER,     (0b11 << 8)
.equ DESC_SH_NONE,      (0b00 << 8)
.equ DESC_ATTR_DEVICE,  (0 << 2)
.equ DESC_ATTR_NORMAL,  (1 << 2)
.equ DESC_AP_KERNEL,    (0 << 6)       // EL1 RW, EL0 no access
.equ DESC_AP_KERNEL_RO, (0b10 << 6)    // EL1 RO, EL0 no access
.equ DESC_PXN,          (1 << 53)
.equ DESC_UXN,          (1 << 54)

.equ BLOCK_FLAGS_DEVICE, (DESC_BLOCK | DESC_AF | DESC_SH_NONE | DESC_AP_KERNEL | DESC_ATTR_DEVICE | DESC_PXN | DESC_UXN)
.equ BLOCK_FLAGS_NORMAL, (DESC_BLOCK | DESC_AF | DESC_SH_INNER | DESC_AP_KERNEL | DESC_ATTR_NORMAL)
.equ BLOCK_FLAGS_NORMAL_NX, (BLOCK_FLAGS_NORMAL | DESC_PXN | DESC_UXN)
.equ BLOCK_FLAGS_KERNEL_TEXT,   (DESC_BLOCK | DESC_AF | DESC_SH_INNER | DESC_AP_KERNEL_RO | DESC_ATTR_NORMAL | DESC_UXN)
.equ BLOCK_FLAGS_KERNEL_RODATA, (DESC_BLOCK | DESC_AF | DESC_SH_INNER | DESC_AP_KERNEL_RO | DESC_ATTR_NORMAL | DESC_PXN | DESC_UXN)
.equ BLOCK_FLAGS_KERNEL_DATA,   (DESC_BLOCK | DESC_AF | DESC_SH_INNER | DESC_AP_KERNEL | DESC_ATTR_NORMAL | DESC_PXN | DESC_UXN)

// Non-Cacheable block flags for DMA buffers (MAIR index 2 = 0x44)
.equ DESC_ATTR_NC,       (2 << 2)
.equ BLOCK_FLAGS_NC,     (DESC_BLOCK | DESC_AF | DESC_SH_INNER | DESC_AP_KERNEL | DESC_ATTR_NC | DESC_PXN | DESC_UXN)

// DMA NC region: 2MB block at physical 0x5000_0000
// L2 index = (0x50000000 - 0x40000000) / 0x200000 = 128
.equ NC_L2_INDEX,        128

// MAIR attributes
.equ MAIR_ATTR_DEVICE,  0x00
.equ MAIR_ATTR_NORMAL,  0xFF
.equ MAIR_ATTR_NC,      0x44
.equ MAIR_EL1_VALUE,    (MAIR_ATTR_DEVICE | (MAIR_ATTR_NORMAL << 8) | (MAIR_ATTR_NC << 16))

// TCR configuration (4KB granule, 48-bit VA, inner-shareable, WBWA)
.equ TCR_T0SZ,           16
.equ TCR_T1SZ,           (16 << 16)
.equ TCR_TG0_4K,         (0b00 << 14)
.equ TCR_TG1_4K,         (0b10 << 30)
.equ TCR_SH0_INNER,      (0b11 << 12)
.equ TCR_SH1_INNER,      (0b11 << 28)
.equ TCR_ORGN0_WBWA,     (0b01 << 10)
.equ TCR_IRGN0_WBWA,     (0b01 << 8)
.equ TCR_ORGN1_WBWA,     (0b01 << 26)
.equ TCR_IRGN1_WBWA,     (0b01 << 24)
.equ TCR_VALUE,          (TCR_T0SZ | TCR_T1SZ | TCR_TG0_4K | TCR_TG1_4K | TCR_SH0_INNER | TCR_SH1_INNER | TCR_ORGN0_WBWA | TCR_IRGN0_WBWA | TCR_ORGN1_WBWA | TCR_IRGN1_WBWA)

_start:
    // Disable interrupts (should already be disabled)
    msr daifset, #0xf

    // Read CPU ID from MPIDR_EL1 (Aff0 field, bits 7:0)
    mrs x0, mpidr_el1
    and x0, x0, #0xFF
    cbnz x0, secondary_cpu_entry    // CPUs 1+ take x0 as their number

    // CPU 0 continues to existing boot path...

    // Check current exception level
    mrs x0, currentel
    lsr x0, x0, #2
    and x0, x0, #3

    // If at EL2, drop to EL1
    cmp x0, #2
    b.eq drop_to_el1

    // If at EL1, continue to init
    cmp x0, #1
    b.eq el1_init

    // If at EL3 or EL0, something is wrong - just hang
    b hang

drop_to_el1:
    // Configure EL2 for EL1 execution

    // HCRX_EL2, where FEAT_HCX implements it (ID_AA64MMFR1_EL1.HCX, bits
    // [43:40]): MSCEn (bit 11) lets EL1 and EL0 execute the FEAT_MOPS CPY*
    // and SET* instructions the user copies use, and MCE2 (bit 10) clear
    // keeps their Memory Copy exceptions at EL1. The other controls stay 0.
    // Only where EL3 is not implemented (ID_AA64PFR0_EL1.EL3, bits [15:12],
    // 0): firmware at EL3 that leaves SCR_EL3.HXEn clear traps an EL2 access
    // to HCRX_EL2 to EL3, and EL2 can neither read HXEn nor catch the trap.
    // There HCRX_EL2 stays as firmware left it; if EL1's CPY* are then
    // undefined, a copy resumes in the word routine.
    mrs x0, ID_AA64PFR0_EL1
    ubfx x0, x0, #12, #4
    cbnz x0, .Lhcrx_done_boot
    mrs x0, ID_AA64MMFR1_EL1
    ubfx x0, x0, #40, #4
    cbz x0, .Lhcrx_done_boot
    mov x0, #(1 << 11)
    msr s3_4_c1_c2_2, x0
.Lhcrx_done_boot:

    // HCR_EL2: Set RW bit (AArch64 for EL1), clear all virtualization
    mov x0, #(1 << 31)      // RW = 1 (AArch64 at EL1)
    msr hcr_el2, x0

    // SCTLR_EL1: Reset value (MMU off, caches off)
    mov x0, #0
    orr x0, x0, #(1 << 29)  // LSMAOE
    orr x0, x0, #(1 << 28)  // nTLSMD
    orr x0, x0, #(1 << 23)  // SPAN (don't auto-set PAN on exception entry)
    orr x0, x0, #(1 << 11)  // EOS (exception return on stack)
    msr sctlr_el1, x0

    // SPSR_EL2: Return to EL1h (EL1 with SP_EL1)
    mov x0, #0x3c5          // M[4:0] = EL1h (0b00101), DAIF masked
    msr spsr_el2, x0

    // ELR_EL2: Return address (el1_init)
    adr x0, el1_init
    msr elr_el2, x0

    // Return to EL1.
    // RESUME_PC_ERET_EXEMPT: consumes no stored resume PC. ELR_EL2 was just
    // loaded from `adr el1_init`, a link-time constant in this file, so there
    // is no value here for a producer to corrupt and nothing to admit.
    eret

el1_init:
    // Now running at EL1

    // Permit userspace FP/SIMD (CPACR_EL1.FPEN = 0b11). This encoding also
    // permits EL1, so kernel code must remain general-registers-only: exception
    // and context-switch frames do not preserve FP/SIMD state.
    mov x0, #(3 << 20)      // FPEN = 0b11 (no trapping of FP/SIMD)
    msr cpacr_el1, x0
    isb

    // Clear PAN — architecturally UNKNOWN if we entered EL1 directly
    // (the EL2 path sets PAN=0 via SPSR_EL2, but be safe)
    // MSR PSTATE.PAN requires FEAT_PAN (ARMv8.1) and is UNDEFINED on ARMv8.0-A.
    // VBAR_EL1 is not programmed yet, so an unguarded write would silently hang
    // boot. x0 is dead here and reloaded immediately afterwards.
    // Encoding: MSR PAN, #0 = 0xD500409F
    mrs  x0, ID_AA64MMFR1_EL1
    ubfx x0, x0, #20, #4        // ID_AA64MMFR1_EL1.PAN
    cbz  x0, 77f                // FEAT_PAN absent (ARMv8.0-A) -> skip the PAN write
    .inst 0xd500409f            // MSR PAN, #0
77:
    isb

    // Set up boot stack pointer (low)
    ldr x0, =__boot_stack_top
    mov sp, x0

    // Zero kernel BSS section (linked in higher half)
    ldr x0, =__bss_start
    ldr x1, =__bss_end
    ldr x2, =KERNEL_VIRT_BASE
    sub x0, x0, x2
    sub x1, x1, x2
zero_bss:
    cmp x0, x1
    b.ge bss_done
    str xzr, [x0], #8
    b zero_bss
bss_done:

    // Set VBAR_EL1 to boot exception vectors (low)
    ldr x0, =exception_vectors_boot
    msr vbar_el1, x0
    isb

    // Set up MMU and enable high-half mapping
    bl setup_mmu

    // Switch to CPU 0's high-half kernel stack: per-CPU slot 0's
    // idle/exception half (linker.ld), the stack init_idle gives idle/0.
    // The low boot stack above serves only the MMU-off code: it sits directly
    // above the boot page tables with no guard, and kernel_main's mount path
    // is deeper than its 64 KiB (#3685).
    ldr x0, =__boot_thread_stack_top
    mov sp, x0

    // Switch to runtime exception vectors (high)
    ldr x0, =exception_vectors
    msr vbar_el1, x0
    isb

    // Jump to Rust kernel_main (high)
    // x0 = hw_config_ptr (0 = QEMU, non-zero = Parallels loader passes HardwareConfig*)
    ldr x1, =kernel_main
    mov x0, #0
    br x1

    // If kernel_main returns, hang
hang:
    wfi
    b hang

/*
 * Boot Exception Vector Table (low)
 *
 * Minimal handlers until MMU is enabled and runtime vectors are installed.
 */
.section .text.vectors.boot
.balign 0x800
.global exception_vectors_boot
exception_vectors_boot:
    .rept 16
    b boot_unhandled_exception
    .balign 0x80
    .endr

boot_unhandled_exception:
    wfi
    b boot_unhandled_exception

/*
 * Exception Vector Table (runtime, high)
 *
 * ARM64 requires 16 entries, each 128 bytes (0x80), aligned to 2048 bytes.
 * 4 exception types × 4 source contexts = 16 vectors
 */
.section .text.vectors
.balign 0x800
.global exception_vectors
exception_vectors:

// Current EL with SP_EL0 (shouldn't happen in kernel)
.balign 0x80
curr_el_sp0_sync:
    b unhandled_exception
.balign 0x80
curr_el_sp0_irq:
    b unhandled_exception
.balign 0x80
curr_el_sp0_fiq:
    b unhandled_exception
.balign 0x80
curr_el_sp0_serror:
    b unhandled_exception

// Current EL with SP_ELx (kernel mode)
.balign 0x80
curr_el_spx_sync:
    // The handler builds its frame through SP. With SCTLR_EL1.SA set, an SP
    // that is not 16-byte aligned makes that store fault again, here, for ever,
    // so a misaligned SP is replaced first. The test touches no memory and keeps
    // x0: SP and x0 trade values through their sum. PSTATE.NZCV is free, as
    // SPSR_EL1 holds the interrupted flags.
    add sp, sp, x0           // SP = sp + x0
    sub x0, sp, x0           // x0 = sp
    tst x0, #0xf
    b.ne 1f
    sub x0, sp, x0           // x0 as it was
    sub sp, sp, x0           // SP as it was
    b sync_exception_handler
1:  // The kernel ends here (handle_sync_exception, SP alignment). FAR_EL1, which
    // this exception leaves UNKNOWN (Arm ARM, FAR_EL1), carries the SP to the
    // report. SP stays the sum of the two, for x0.
    msr far_el1, x0
    // A wrong SP says nothing of the room below it, where a guard page may be.
    // The report runs on this CPU's idle stack, half of its 1 MiB down, below
    // what an interrupted idle loop has there.
    mrs x0, tpidr_el1
    cbz x0, 2f
    ldr x0, [x0, #PERCPU_IDLE_STACK_TOP]
    cbz x0, 2f
    sub x0, x0, #0x80, lsl #12
    b 3f
2:  // Early in boot, the boot stack is the only one.
    mrs x0, far_el1
    and x0, x0, #~0xf
3:  // SP and x0 trade values, and then x0 is the sum less the SP that was.
    add sp, sp, x0
    sub x0, sp, x0
    sub sp, sp, x0
    str x1, [sp, #-16]!
    mrs x1, far_el1
    sub x0, x0, x1
    ldr x1, [sp], #16
    b sync_exception_handler
.balign 0x80
curr_el_spx_irq:
    b irq_handler
.balign 0x80
curr_el_spx_fiq:
    b irq_handler
.balign 0x80
curr_el_spx_serror:
    b unhandled_exception

// Lower EL using AArch64 (user mode)
.balign 0x80
lower_el_aarch64_sync:
    b lower_el_sync_dispatch
.balign 0x80
lower_el_aarch64_irq:
    b irq_handler
.balign 0x80
lower_el_aarch64_fiq:
    b irq_handler
.balign 0x80
lower_el_aarch64_serror:
    b unhandled_exception

// Lower EL using AArch32 (not supported)
.balign 0x80
lower_el_aarch32_sync:
    b unhandled_exception
.balign 0x80
lower_el_aarch32_irq:
    b unhandled_exception
.balign 0x80
lower_el_aarch32_fiq:
    b unhandled_exception
.balign 0x80
lower_el_aarch32_serror:
    b unhandled_exception

/*
 * Exception handlers
 */
// -----------------------------------------------------------------------------
// MMU setup (boot-time, low)
// -----------------------------------------------------------------------------
.section .text.boot

setup_mmu:
    str x30, [sp, #-16]!    // Save link register
    // Zero page tables
    ldr x0, =ttbr0_l0
    bl zero_table
    ldr x0, =ttbr0_l1
    bl zero_table
    ldr x0, =ttbr0_l2_ram
    bl zero_table
    ldr x0, =ttbr1_l0
    bl zero_table
    ldr x0, =ttbr1_l1
    bl zero_table
    ldr x0, =ttbr1_l2_ram
    bl zero_table

    // TTBR0 L0[0] -> L1
    ldr x0, =ttbr0_l0
    ldr x1, =ttbr0_l1
    orr x1, x1, #DESC_TABLE
    str x1, [x0]

    // TTBR0 L1[0] = device (0x0000_0000 - 0x3FFF_FFFF), non-global
    ldr x0, =ttbr0_l1
    ldr x1, =0x00000000
    ldr x2, =(BLOCK_FLAGS_DEVICE | DESC_NG)
    orr x1, x1, x2
    str x1, [x0, #0]

    // TTBR0 L1[1] -> L2 table (0x4000_0000 - 0x7FFF_FFFF)
    // Uses L2 to carve out a 2MB NC block for DMA at 0x5000_0000
    ldr x1, =ttbr0_l2_ram
    orr x1, x1, #DESC_TABLE
    str x1, [x0, #8]

    // Fill TTBR0 L2: 512 x 2MB blocks, index NC_L2_INDEX = NC, rest = Normal,
    // every block non-global
    ldr x0, =ttbr0_l2_ram
    ldr x2, =DESC_NG
    bl fill_l2_ram

    // TTBR1 L0[0] -> L1
    ldr x0, =ttbr1_l0
    ldr x1, =ttbr1_l1
    orr x1, x1, #DESC_TABLE
    str x1, [x0]

    // TTBR1 L1[0] = device (high-half direct map, includes PL011 @ 0x0900_0000)
    ldr x0, =ttbr1_l1
    ldr x1, =0x00000000
    ldr x2, =BLOCK_FLAGS_DEVICE
    orr x1, x1, x2
    str x1, [x0, #0]

    // TTBR1 L1[1] -> L2 table (high-half direct map 0x4000_0000 - 0x7FFF_FFFF)
    // Same NC carveout for .dma section at 0xFFFF_0000_5000_0000
    ldr x1, =ttbr1_l2_ram
    orr x1, x1, #DESC_TABLE
    str x1, [x0, #8]

    // Fill TTBR1 L2: same layout as TTBR0, global
    ldr x0, =ttbr1_l2_ram
    mov x2, #0
    bl fill_l2_ram

    // TTBR1 L1[2] = normal (high-half direct map)
    ldr x0, =ttbr1_l1
    ldr x1, =0x80000000
    ldr x2, =BLOCK_FLAGS_NORMAL
    orr x1, x1, x2
    str x1, [x0, #16]

    // TTBR1 L1[3] = normal (high-half direct map)
    ldr x1, =0xC0000000
    ldr x2, =BLOCK_FLAGS_NORMAL
    orr x1, x1, x2
    str x1, [x0, #24]

    // PCI ECAM gets its own Device mapping from the DTB later.
    ldr x0, =MAIR_EL1_VALUE
    msr mair_el1, x0
    ldr x0, =TCR_VALUE
    // PARange encodings 0..5 match IPS. The current 4 KiB format
    // has 48 output bits (DS=0), so cap at encoding 5.
    mrs x1, id_aa64mmfr0_el1
    and x1, x1, #0xf
    mov x2, #5
    cmp x1, x2
    csel x1, x1, x2, ls
    orr x0, x0, x1, lsl #32
    msr tcr_el1, x0
    isb

    // TTBRs
    ldr x0, =ttbr0_l0
    msr ttbr0_el1, x0
    ldr x0, =ttbr1_l0
    msr ttbr1_el1, x0
    dsb ishst
    tlbi vmalle1
    dsb ish
    isb

    // MMU-off writes bypassed the cache. Discard stale cache lines before
    // table walks and Rust accesses become WBWA; finish maintenance at PoC.
    dsb sy
    ldr x0, =ttbr0_l0
    ldr x1, =__boot_stack_top
    bl invalidate_boot_range
    ldr x0, =__bss_start
    ldr x1, =__bss_end
    ldr x2, =KERNEL_VIRT_BASE
    sub x0, x0, x2
    sub x1, x1, x2
    bl invalidate_boot_range
    dsb sy
    ic iallu
    dsb sy
    isb

    // Enable MMU
    mrs x0, sctlr_el1
    // Clear WXN (bit 19)
    mov x1, #(1 << 19)
    bic x0, x0, x1
    // Set M (bit 0)
    orr x0, x0, #1
    // Rust uses exclusive accesses for atomics. With C clear, real ARM CPUs
    // can reject those accesses to otherwise cacheable RAM (DFSC 0x35).
    // Enable both caches, as the secondary CPU boot path already does.
    orr x0, x0, #(1 << 2)
    orr x0, x0, #(1 << 12)
    msr sctlr_el1, x0
    isb

    ldr x30, [sp], #16      // Restore link register
    ret

// Invalidate [x0, x1) while MMU and caches are off. The range was written
// non-cacheably, so invalidate (not clean) any stale copy left by firmware.
invalidate_boot_range:
    mrs x2, ctr_el0
    ubfx x2, x2, #16, #4
    mov x3, #4
    lsl x2, x3, x2
    sub x3, x2, #1
    bic x0, x0, x3
1:
    cmp x0, x1
    b.hs 2f
    dc ivac, x0
    add x0, x0, x2
    b 1b
2:
    ret

// Zero a 4KB table at x0
zero_table:
    mov x1, #512              // 512 entries * 8 bytes = 4096
    mov x2, x0
zero_table_loop:
    str xzr, [x2], #8
    subs x1, x1, #1
    b.ne zero_table_loop
    ret

// Fill L2 table at x0 with 512 x 2MB block entries for 0x4000_0000 - 0x7FFF_FFFF.
// Kernel image blocks receive section-specific W^X permissions. Entry
// NC_L2_INDEX (physical 0x5000_0000) is writable, non-cacheable, and XN.
// x2 holds attribute bits or-ed into every entry (DESC_NG for TTBR0, 0 for TTBR1).
fill_l2_ram:
    mov x1, #0                // i = 0
    ldr x3, =0x40000000       // base physical address
    ldr x4, =BLOCK_FLAGS_NORMAL_NX
    ldr x5, =BLOCK_FLAGS_NC
    ldr x8, =BLOCK_FLAGS_KERNEL_TEXT
    ldr x9, =BLOCK_FLAGS_KERNEL_RODATA
    ldr x10, =BLOCK_FLAGS_KERNEL_DATA
    ldr x11, =__boot_text_block_end
    ldr x12, =__kernel_text_phys_start
    ldr x13, =__kernel_text_phys_end
    ldr x14, =__kernel_rodata_phys_end
    ldr x15, =__kernel_writable_phys_end
fill_l2_loop:
    lsl x6, x1, #21           // offset = i * 2MB (0x200000)
    add x6, x6, x3            // phys = 0x40000000 + offset

    // Defaults outside the kernel image are writable normal memory with PXN+UXN.
    // Apply increasingly specific kernel ranges without adding
    // conditional branches to this CONDBR19-sensitive assembly file.
    mov x7, x4
    cmp x6, x15
    csel x7, x10, x7, lo      // boot BSS + .data/.bss/stack: EL1 RW, PXN+UXN
    cmp x6, x14
    csel x7, x9, x7, lo       // .rodata: EL1 RO, PXN+UXN
    cmp x6, x13
    csel x7, x8, x7, lo       // runtime .text: EL1 RO, executable, UXN
    cmp x6, x12
    csel x7, x10, x7, lo      // low boot BSS between the two text ranges
    cmp x6, x11
    csel x7, x8, x7, lo       // low boot .text: EL1 RO, executable, UXN

    cmp x1, #NC_L2_INDEX
    csel x7, x5, x7, eq       // .dma: writable NC, PXN+UXN
    orr x6, x6, x7            // entry = phys | flags
    orr x6, x6, x2            // entry |= caller's extra attributes (nG)
    str x6, [x0, x1, lsl #3]  // L2[i] = entry
    add x1, x1, #1
    cmp x1, #512
    b.lt fill_l2_loop
    ret

.section .text

/*
 * Dispatch handler for synchronous exceptions from EL0 (userspace).
 *
 * SVCs (syscalls) are routed to syscall_entry_from_el0 in syscall_entry.S,
 * which has proper interrupt masking, reschedule checks, and TTBR0
 * handling.
 *
 * All other sync exceptions (page faults, etc.) go to the generic
 * sync_exception_handler which passes ESR/FAR to the Rust handler.
 *
 * Preserve x16/x17 before using them as scratch: an exception is not a
 * procedure call, so even the ABI's call-clobbered registers belong to EL0.
 */
lower_el_sync_dispatch:
    stp x16, x17, [sp, #-16]!
    mrs x16, esr_el1
    lsr x17, x16, #26          // Extract EC field (bits [31:26])
    cmp x17, #0x15              // EC 0x15 = SVC instruction from AArch64
    ldp x16, x17, [sp], #16    // LDP preserves the comparison flags
    b.ne sync_exception_handler
    b syscall_entry_from_el0

sync_exception_handler:
    // Save all registers
    sub sp, sp, #272        // 33 registers × 8 bytes + 8 padding
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    mrs x0, elr_el1
    mrs x1, spsr_el1
    stp x30, x0, [sp, #240]
    str x1, [sp, #256]
    // The return SP, kept in the frame's padding slot on this thread's own
    // stack (E2.9): an EL1 return reloads it from here, so an IRQ nested
    // after the handler unmasks, or a resume on another CPU after a sleep,
    // cannot hand the return another stack through the per-CPU slot.
    add x3, sp, #272
    str x3, [sp, #264]

    // Pre-set user_rsp_scratch = sp + 272 (the return SP if no redirect).
    // If handle_sync_exception redirects to idle, Rust will overwrite this
    // with the idle thread's boot stack, just like the IRQ handler does.
    // PERCPU_USER_RSP_SCRATCH_OFFSET = 40
    mrs x2, tpidr_el1
    // Runtime vectors are installed before per-CPU initialization. An early
    // fault must preserve ESR/ELR/FAR for GDB, never touch storage at address 0.
    cbz x2, unhandled_exception
    // In an open return window, user_rsp_scratch is the interrupted return's.
    ldr w3, [x2, #PERCPU_CONTEXT_COUNT]
    tbnz w3, #RETURN_WINDOW_BIT, .Lsync_return_sp_kept
    add x3, sp, #272
    str x3, [x2, #40]
.Lsync_return_sp_kept:

    // Call Rust handler
    mov x0, sp              // Pass frame pointer
    mrs x1, esr_el1         // Pass ESR
    mrs x2, far_el1         // Pass FAR
    bl handle_sync_exception

    // Read ELR from exception frame (modified by Rust handler if redirected)
    ldr x1, [sp, #248]       // x1 = frame.elr

    // Admit EL1 and EL0 resume PCs through their shared window predicates.
    ldr x2, [sp, #256]       // x2 = frame.spsr
    and x3, x2, #0xF         // x3 = M[3:0]
    cbz x3, .Lsync_el0_check
    RESUME_PC_EL1_OK x1, x3, x4, x5, 10f
    b .Lsync_el1_refuse

.Lsync_el0_check:
    RESUME_PC_EL0_OK x1, x3, 10f

.Lsync_el0_refuse:
    mrs x3, tpidr_el1
    cbz x3, .Lsync_el0_guard_recorded
    RESUME_PC_RECORD x3, sp, x1, x2, 17, x4, x5
.Lsync_el0_guard_recorded:
    adrp x1, aarch64_resume_pc_refused_el0
    add x1, x1, :lo12:aarch64_resume_pc_refused_el0
    str x1, [sp, #248]       // frame.elr = EL0 refusal trampoline
    mov x2, #0x5             // EL1h, interrupts enabled
    str x2, [sp, #256]       // frame.spsr = 0x5
    b 10f

.Lsync_el1_refuse:
    // Branch-only record, published by writing source last. Never perform
    // UART or other I/O in this return corridor.
    mrs x3, tpidr_el1
    cbz x3, 11f
    RESUME_PC_RECORD x3, sp, x1, x2, 1, x4, x5
11:
    // Redirect to idle on the CPU-owned idle stack, not a reclaimable stack.
    adrp x1, idle_loop_arm64
    add x1, x1, :lo12:idle_loop_arm64
    // Write safe values to frame
    str x1, [sp, #248]       // frame.elr = idle_loop_arm64
    mov x2, #0x5              // EL1h, interrupts enabled
    str x2, [sp, #256]       // frame.spsr = 0x5
10:
    msr elr_el1, x1
    // An EL1 return goes back to the frame's own stack, recorded at entry,
    // unless it was redirected to idle: the redirect chose the idle stack
    // and wrote it into user_rsp_scratch, the one use of that slot here.
    adrp x3, idle_loop_arm64
    add x3, x3, :lo12:idle_loop_arm64
    cmp x1, x3
    b.ne .Lsync_frame_sp
.Lsync_el1_idle_sp:
    mrs x3, tpidr_el1
    ldr x3, [x3, #40]         // x3 = user_rsp_scratch (the idle stack)
    str x3, [sp, #264]
.Lsync_frame_sp:
    // DAIF as saved on an EL1 return, so an exception taken in a masked
    // section returns masked. An EL0 return runs user mode unmasked. The
    // redirects above write SPSR 0x5 (EL1h, unmasked) on purpose.
    ldr x1, [sp, #256]       // x1 = frame.spsr
    tst x1, #0xF
    b.ne .Lsync_spsr_ready
.Lsync_el0_daif:
    bic x1, x1, #0xC0        // EL0: clear DAIF.I+F
.Lsync_spsr_ready:
    msr spsr_el1, x1
    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    // Skip x16 here - will be restored via per-CPU scratch after SP switch
    ldr x17, [sp, #136]      // Restore x17 only
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldr x30, [sp, #240]

    // Save frame.x16 to per-CPU ERET scratch (offset 96), using x16/x17 as scratch
    mrs x16, tpidr_el1       // x16 = percpu base
    ldr x17, [sp, #128]      // x17 = frame.x16 (temp)
    str x17, [x16, #96]      // percpu.eret_scratch = frame.x16

    // Re-restore x17 from frame (was used as temp above)
    ldr x17, [sp, #136]      // x17 = frame.x17 (final value)

    // Set SP based on ERET destination:
    // - EL0 return: use kernel_stack_top (offset 16) — always correct
    // - EL1 return: the return SP in the frame (offset 264), set above
    // CRITICAL: Use x16 (scratch, saved in eret_scratch) for SPSR check.
    // Do NOT use x17 — it holds the restored frame value needed after ERET.
    mrs x16, spsr_el1        // x16 = SPSR (x16 is scratch)
    and x16, x16, #0xF       // x16 = M[3:0]
    cbnz x16, 70f            // If M != 0 (EL1), use the frame's return SP
    // EL0 return: use kernel_stack_top (offset 16)
    mrs x16, tpidr_el1
    ldr x16, [x16, #16]      // x16 = kernel_stack_top
    b 71f
70: // EL1 return: the frame's return SP
    ldr x16, [sp, #264]
71: mov sp, x16               // SP = correct stack

    // Restore x16 from per-CPU ERET scratch
    mrs x16, tpidr_el1
    ldr x16, [x16, #96]      // x16 = saved frame.x16

    // RESUME_PC_ERET_ADMITTED: frame.elr reached ELR_EL1 through the
    // RESUME_PC_EL1_OK / RESUME_PC_EL0_OK arms of this handler, whose refusal
    // path publishes a RESUME_PC_RECORD and redirects.
    eret

irq_handler:
    // Save caller-saved registers
    sub sp, sp, #272
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    mrs x0, elr_el1
    mrs x1, spsr_el1
    stp x30, x0, [sp, #240]
    str x1, [sp, #256]

    // Call Rust IRQ handler with x0 = exception-frame base.
    mov x0, sp
    bl handle_irq

    // The return-to-user continuation (E2.9): for an IRQ taken from EL0,
    // after handle_irq's EOI and before the switch decision, on this
    // thread's own stack. It writes any owed signal frame in task context,
    // with interrupts enabled, and returns with them masked.
    mov x0, sp
    bl aarch64_user_work

    // Check if we need to reschedule before returning from IRQ
    // from_el0 = 1 if SPSR_EL1.M[3:2] indicates EL0 (bit 2 == 0)
    //
    // CRITICAL: Read from the SAVED frame, not the hardware SPSR_EL1 register.
    // handle_irq may trigger nested synchronous exceptions (data aborts, CoW
    // faults, etc.) whose handlers overwrite SPSR_EL1 with an EL1h value.
    // After the nested handler's ERET, SPSR_EL1 no longer reflects the original
    // exception context. Reading from the frame (saved before handle_irq) gives
    // the correct value.
    ldr x1, [sp, #256]      // Load original SPSR from saved exception frame
    and x1, x1, #0x4
    cmp x1, #0
    cset x1, eq

    // Pre-set user_rsp_scratch to current SP + 272 (the return SP if no switch)
    // If a context switch happens, Rust code will overwrite this with new thread's SP
    // PERCPU_USER_RSP_SCRATCH_OFFSET = 40
    //
    // GUARD: If per-CPU data is not yet initialized (tpidr_el1 == 0), skip the
    // context switch path entirely. Early boot interrupts (e.g., AHCI SPI 34
    // during ext2 init) fire before per_cpu_aarch64::init() sets tpidr_el1.
    // All per-CPU reads/writes below would fault at address 0+offset.
    mrs x2, tpidr_el1
    cbz x2, 50f

    // --- Normal path: per-CPU data is available ---
    // Record this interrupt's return SP. In an open return window,
    // user_rsp_scratch is the interrupted return's, so it goes into the nested
    // slot (offset 48), and the exit below takes it from there. Interrupts are
    // masked from here to the ERET, so one slot is enough.
    ldr w3, [x2, #PERCPU_CONTEXT_COUNT]
    tbnz w3, #RETURN_WINDOW_BIT, .Lirq_in_return_window
    add x3, sp, #272
    str x3, [x2, #40]
    b .Lirq_return_sp_kept
.Lirq_in_return_window:
    add x3, sp, #272
    str x3, [x2, #48]
.Lirq_return_sp_kept:

    mov x0, sp
    bl check_need_resched_and_switch_arm64

    // After a context switch x0 is the dispatched frame, staged on this CPU's
    // scheduler stack. Restore from the copy: once SP is off the old thread's
    // kernel stack, clear the mark that holds another CPU off the old thread,
    // which the switch has already requeued (#1785). The call is one store,
    // with no lock. x0 == 0 leaves SP on the frame this exception pushed.
    cbz x0, .Lirq_frame_ready
    mov sp, x0
    bl aarch64_complete_exception_switch
.Lirq_frame_ready:

    // Read ELR from exception frame (written by dispatch function if context switched).
    ldr x16, [sp, #248]      // x16 = frame.elr

    // Admit EL1 and EL0 resume PCs through their shared window predicates.
    ldr x1, [sp, #256]       // x1 = frame.spsr
    and x2, x1, #0xF         // x2 = M[3:0]
    cbz x2, .Lirq_el0_check
    RESUME_PC_EL1_OK x16, x2, x3, x4, 1f
    b .Lirq_el1_refuse

.Lirq_el0_check:
    RESUME_PC_EL0_OK x16, x2, 1f

.Lirq_el0_refuse:
    mrs x2, tpidr_el1
    cbz x2, .Lirq_el0_guard_recorded
    RESUME_PC_RECORD x2, sp, x16, x1, 18, x3, x4
.Lirq_el0_guard_recorded:
    adrp x16, aarch64_resume_pc_refused_el0
    add x16, x16, :lo12:aarch64_resume_pc_refused_el0
    str x16, [sp, #248]      // frame.elr = EL0 refusal trampoline
    mov x1, #0x5             // EL1h, interrupts enabled
    str x1, [sp, #256]       // frame.spsr = 0x5
    ldr x1, [sp, #8]         // Re-restore x1 from frame
    b 1f

.Lirq_el1_refuse:
    // Branch-only record, published by writing source last. Never perform
    // UART or other I/O in this return corridor.
    mrs x2, tpidr_el1
    cbz x2, 2f
    RESUME_PC_RECORD x2, sp, x16, x1, 2, x3, x4
2:
    // Redirect to idle on the CPU-owned idle stack, not a reclaimable stack.
    adrp x16, idle_loop_arm64
    add x16, x16, :lo12:idle_loop_arm64
    str x16, [sp, #248]      // frame.elr = idle_loop_arm64
    mov x1, #0x5              // EL1h, interrupts enabled
    str x1, [sp, #256]       // frame.spsr = 0x5
    ldr x1, [sp, #8]          // Re-restore x1 from frame
1:
    // A frame returning to EL0 starts its thread's user CPU time here, after
    // the dispatch above installed its address space. Every register is
    // restored from the frame below, so the call may clobber them.
    mov x0, sp
    bl aarch64_resume_user_time
    ldr x16, [sp, #248]      // x16 = frame.elr, admitted above
    msr elr_el1, x16
    ldr x16, [sp, #256]      // x16 = frame.spsr
    bic x16, x16, #0xC0      // Clear DAIF.I+F — never ERET with IRQs/FIQs masked
    msr spsr_el1, x16

    // Restore all general-purpose registers from the exception frame
    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    // Skip x16 here - will be restored via per-CPU scratch after SP switch
    ldr x17, [sp, #136]      // Restore x17 only
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldr x30, [sp, #240]

    // Save frame.x16 to per-CPU ERET scratch (offset 96), using x16/x17 as scratch
    mrs x16, tpidr_el1       // x16 = percpu base
    ldr x17, [sp, #128]      // x17 = frame.x16 (temp)
    str x17, [x16, #96]      // percpu.eret_scratch = frame.x16

    // Set SP based on ERET destination, and close the return window the switch
    // opened. A nested return leaves it open: it belongs to the outer return,
    // which goes on after this ERET. x16 and x17 are scratch until label 61.
    // - EL0 return (SPSR.M[3:0] == 0): use kernel_stack_top (offset 16).
    // - EL1 nested-IRQ return: use the interrupted outer SP saved in the
    //   per-CPU TSS slot (offset 48), then clear that slot.
    // - Other EL1 return: use user_rsp_scratch (offset 40), which holds the
    //   final kernel resume SP chosen by the outer dispatch path.
    mrs x16, spsr_el1        // x16 = SPSR (x16 is scratch)
    and x16, x16, #0xF       // x16 = M[3:0]
    cbnz x16, 60f            // If M != 0 (EL1), use user_rsp_scratch
    // EL0 return: use kernel_stack_top (offset 16)
    mrs x16, tpidr_el1
    ldr w17, [x16, #PERCPU_CONTEXT_COUNT]
    bic w17, w17, #RETURN_WINDOW
    str w17, [x16, #PERCPU_CONTEXT_COUNT]
    ldr x16, [x16, #16]      // x16 = kernel_stack_top
    b 61f
60: // EL1 return
    mrs x16, tpidr_el1
    ldr x17, [x16, #48]      // x17 = nested EL1 resume SP, if any
    cbz x17, 62f
    str xzr, [x16, #48]      // consume nested resume SP
    mov x16, x17
    b 61f
62:
    ldr w17, [x16, #PERCPU_CONTEXT_COUNT]
    bic w17, w17, #RETURN_WINDOW
    str w17, [x16, #PERCPU_CONTEXT_COUNT]
    ldr x16, [x16, #40]      // x16 = user_rsp_scratch
61: ldr x17, [sp, #136]      // x17 = frame.x17 (final value)
    mov sp, x16               // SP = correct stack

    // Restore x16 from per-CPU ERET scratch
    mrs x16, tpidr_el1
    ldr x16, [x16, #96]      // x16 = saved frame.x16

    // RESUME_PC_ERET_ADMITTED: frame.elr reached ELR_EL1 through the
    // RESUME_PC_EL1_OK / RESUME_PC_EL0_OK arms of this handler, whose refusal
    // path publishes a RESUME_PC_RECORD and redirects.
    eret

50:
    // --- Early boot fast path: per-CPU data NOT initialized (tpidr_el1 == 0) ---
    // Skip context switch, scheduler, and per-CPU scratch entirely.
    // Simply restore all registers from the exception frame and ERET.
    ldr x16, [sp, #248]      // x16 = frame.elr
    msr elr_el1, x16
    ldr x16, [sp, #256]      // x16 = frame.spsr
    bic x16, x16, #0xC0      // Clear DAIF.I+F — never ERET with IRQs/FIQs masked
    msr spsr_el1, x16

    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldr x30, [sp, #240]
    add sp, sp, #272          // Restore SP (undo the sub at entry)
    // RESUME_PC_ERET_EXEMPT: issue #643 site 1, the tpidr_el1 == 0 early-boot
    // arm. The refusal protocol IS the per-CPU record: RESUME_PC_RECORD needs a
    // non-zero tpidr_el1 to publish into, and both redirect targets
    // (idle_loop_arm64, aarch64_resume_pc_refused_el0) need the scheduler. This
    // arm runs before either exists, so admitting here means designing an
    // early-boot refusal path — tracked in #643, not silently absorbed. It is
    // also not a live carrier: it runs before any thread has a saved resume PC.
    eret

unhandled_exception:
    // Read exception info
    mrs x0, esr_el1
    mrs x1, elr_el1
    mrs x2, far_el1
    // Hang - in a real system we'd print diagnostic info
    b hang

/*
 * Stack is now defined in the linker script (64KB)
 * Symbols __stack_bottom and __stack_top are provided by linker.ld
 */

// -----------------------------------------------------------------------------
// Secondary CPU entry (boot-time, low)
// -----------------------------------------------------------------------------
.section .text.boot

.global secondary_cpu_entry
secondary_cpu_entry:
    // PSCI CPU_ON entry point for secondary CPUs.
    // PSCI starts us at EL1 with:
    //   x0 = context_id (cpu_id, passed by release_cpu)
    //   MMU off, caches off, interrupts masked (DAIF set)
    //
    // For the spin-table fallback (non-PSCI), we also branch here from _start,
    // with cpu_id in x0 too. In that case we may be at EL2.

    // Mask all interrupts (should already be masked by PSCI, but be safe)
    msr daifset, #0xf

    // Keep cpu_id in a callee-saved register. PSCI sets only x0: x19 and the
    // others can hold anything here.
    mov x19, x0

    // Compute relocation delta: on VMware, the kernel is loaded at a different
    // physical address than the linker expects (RAM at 0x80000000 vs link at
    // 0x40200000). All `ldr Xn, =symbol` loads get the linker address from the
    // literal pool; we must add the delta to dereference them correctly.
    // x21 = (actual PC of this label) - (linker address of this label)
    adr x21, secondary_cpu_entry
    ldr x22, =secondary_cpu_entry
    sub x21, x21, x22          // x21 = relocation delta (0 on QEMU, 0x40000000 on VMware)

    // Check current exception level
    mrs x0, currentel
    lsr x0, x0, #2
    and x0, x0, #3

    cmp x0, #2
    b.eq secondary_drop_to_el1
    // EL1 (normal PSCI path) - fall through

secondary_el1_init:
    // Permit userspace FP/SIMD. Kernel code remains general-registers-only.
    mov x0, #(3 << 20)
    msr cpacr_el1, x0
    isb

    // Initialize SCTLR_EL1 for PSCI direct-EL1 path.
    // Secondary CPUs inherit whatever the hypervisor set, which may differ
    // from primary. Must match primary CPU's configuration.
    mov x0, #0
    orr x0, x0, #(1 << 29)  // LSMAOE
    orr x0, x0, #(1 << 28)  // nTLSMD
    orr x0, x0, #(1 << 23)  // SPAN (don't auto-set PAN on exception entry)
    orr x0, x0, #(1 << 11)  // EOS
    msr sctlr_el1, x0
    isb

    // Clear PAN (Privileged Access Never).
    // PSTATE.PAN is architecturally UNKNOWN on reset — VMware sets it to 1,
    // which causes permission faults when kernel code accesses user-mapped pages.
    // MSR PSTATE.PAN requires FEAT_PAN (ARMv8.1) and is UNDEFINED on ARMv8.0-A.
    // VBAR_EL1 is not programmed yet, so an unguarded write would silently hang
    // boot. x0 is dead here and reloaded immediately afterwards.
    // Encoding: MSR PAN, #0 = 0xD500409F (op1=000, CRm=0000, op2=100)
    mrs  x0, ID_AA64MMFR1_EL1
    ubfx x0, x0, #20, #4        // ID_AA64MMFR1_EL1.PAN
    cbz  x0, 77f                // FEAT_PAN absent (ARMv8.0-A) -> skip the PAN write
    .inst 0xd500409f            // MSR PAN, #0
77:
    isb

    // Set up per-CPU boot stack (physical addresses, before MMU)
    // Stack top = SMP_STACK_BASE_PHYS + (cpu_id + 1) * 0x20_0000
    // SMP_STACK_BASE_PHYS is set by CPU 0 Rust code to (ram_base + 0x03000000),
    // placed after the full kernel image + BSS to avoid clobbering kernel data.
    // This gives each CPU a 2MB stack region:
    //   CPU 1: base+0x0020_0000 (top) .. base
    //   CPU 2: base+0x0040_0000 (top) .. base+0x0020_0000
    //   CPU 3: base+0x0060_0000 (top) .. base+0x0040_0000
    mov x0, x19              // cpu_id
    add x0, x0, #1           // cpu_id + 1
    lsl x0, x0, #21          // * 0x20_0000 (2MB)
    ldr x1, =SMP_STACK_BASE_PHYS
    add x1, x1, x21          // relocate
    ldr x1, [x1]             // x1 = actual stack base (set by CPU 0)
    add x0, x0, x1
    mov sp, x0

    // DO NOT zero BSS - CPU 0 handles that
    // DO NOT call setup_mmu - reuse CPU 0's page tables

    // Set VBAR_EL1 to boot exception vectors (low) for now
    ldr x0, =exception_vectors_boot
    add x0, x0, x21          // relocate
    msr vbar_el1, x0
    isb

    // Load the same MMU config as CPU 0 (MAIR, TCR, TTBRs).
    // All values come from SMP_*_PHYS variables, which CPU 0's Rust code
    // populates from its actual register values. This handles both
    // QEMU (boot.S page tables/config) and Parallels (loader page tables/config).
    ldr x0, =SMP_MAIR_PHYS
    add x0, x0, x21          // relocate
    ldr x0, [x0]             // x0 = CPU 0's MAIR value
    msr mair_el1, x0
    ldr x0, =SMP_TCR_PHYS
    add x0, x0, x21          // relocate
    ldr x0, [x0]             // x0 = CPU 0's TCR value
    msr tcr_el1, x0
    isb

    // Load TTBR0 from SMP_TTBR0_PHYS (set by CPU 0 Rust code)
    ldr x0, =SMP_TTBR0_PHYS
    add x0, x0, x21          // relocate
    ldr x0, [x0]             // x0 = actual TTBR0 physical address
    msr ttbr0_el1, x0
    // Load TTBR1 from SMP_TTBR1_PHYS
    ldr x0, =SMP_TTBR1_PHYS
    add x0, x0, x21          // relocate
    ldr x0, [x0]             // x0 = actual TTBR1 physical address
    msr ttbr1_el1, x0
    dsb ishst
    isb

    // TLB invalidate before enabling MMU (fresh CPU, stale TLBs)
    tlbi vmalle1
    dsb ish
    isb

    // Enable MMU
    mrs x0, sctlr_el1
    mov x1, #(1 << 19)      // Clear WXN bit
    bic x0, x0, x1
    orr x0, x0, #1          // Set M bit (MMU enable)
    orr x0, x0, #(1 << 2)   // Set C bit (data cache enable)
    orr x0, x0, #(1 << 12)  // Set I bit (instruction cache enable)
    msr sctlr_el1, x0
    isb

    // Switch to high-half stack (SP += KERNEL_VIRT_BASE)
    // Use mov/movk instead of ldr= to avoid literal pool dependency
    mov x0, sp
    mov x1, xzr
    movk x1, #0xFFFF, lsl #48   // x1 = 0xFFFF_0000_0000_0000
    add x0, x0, x1
    mov sp, x0

    // Switch to runtime exception vectors (high)
    ldr x0, =exception_vectors
    msr vbar_el1, x0
    isb

    // Call secondary_cpu_entry_rust(cpu_id)
    // x19 still holds cpu_id
    mov x0, x19
    ldr x1, =secondary_cpu_entry_rust
    br x1

secondary_drop_to_el1:
    // Configure EL2 for EL1 execution (same as CPU 0)
    // HCRX_EL2, where FEAT_HCX implements it (ID_AA64MMFR1_EL1.HCX, bits
    // [43:40]): MSCEn (bit 11) lets EL1 and EL0 execute the FEAT_MOPS CPY*
    // and SET* instructions the user copies use, and MCE2 (bit 10) clear
    // keeps their Memory Copy exceptions at EL1. The other controls stay 0.
    // Only where EL3 is not implemented (ID_AA64PFR0_EL1.EL3, bits [15:12],
    // 0), as for the boot CPU: an EL2 access to HCRX_EL2 traps to EL3 when
    // firmware leaves SCR_EL3.HXEn clear.
    mrs x0, ID_AA64PFR0_EL1
    ubfx x0, x0, #12, #4
    cbnz x0, .Lhcrx_done_secondary
    mrs x0, ID_AA64MMFR1_EL1
    ubfx x0, x0, #40, #4
    cbz x0, .Lhcrx_done_secondary
    mov x0, #(1 << 11)
    msr s3_4_c1_c2_2, x0
.Lhcrx_done_secondary:
    mov x0, #(1 << 31)      // HCR_EL2: RW = 1 (AArch64 at EL1)
    msr hcr_el2, x0

    mov x0, #0
    orr x0, x0, #(1 << 29)  // LSMAOE
    orr x0, x0, #(1 << 28)  // nTLSMD
    orr x0, x0, #(1 << 23)  // SPAN (don't auto-set PAN on exception entry)
    orr x0, x0, #(1 << 11)  // EOS
    msr sctlr_el1, x0

    mov x0, #0x3c5          // SPSR_EL2: EL1h, DAIF masked
    msr spsr_el2, x0

    adr x0, secondary_el1_init
    msr elr_el2, x0
    // RESUME_PC_ERET_EXEMPT: consumes no stored resume PC. ELR_EL2 was just
    // loaded from `adr secondary_el1_init`, a link-time constant in this file.
    eret

secondary_hang:
    wfi
    b secondary_hang

// -----------------------------------------------------------------------------
// Physical address of secondary_cpu_entry, stored in .rodata (high-half).
// Rust code cannot reference secondary_cpu_entry directly because the
// .text.boot -> .text gap exceeds AArch64 ADRP range (+/- 4 GiB).
// -----------------------------------------------------------------------------
.section .rodata
.balign 8
.global SECONDARY_CPU_ENTRY_PHYS
SECONDARY_CPU_ENTRY_PHYS:
    .quad secondary_cpu_entry

// Pointers to SMP_TTBR0_PHYS and SMP_TTBR1_PHYS variables (in .bss.boot).
// Rust writes CPU 0's actual TTBR0/TTBR1 to these so secondary CPUs use
// the correct page tables (which may be from the Parallels loader, not boot.S).
.global SMP_TTBR0_PTR
SMP_TTBR0_PTR:
    .quad SMP_TTBR0_PHYS
.global SMP_TTBR1_PTR
SMP_TTBR1_PTR:
    .quad SMP_TTBR1_PHYS
.global SMP_MAIR_PTR
SMP_MAIR_PTR:
    .quad SMP_MAIR_PHYS
.global SMP_TCR_PTR
SMP_TCR_PTR:
    .quad SMP_TCR_PHYS
.global SMP_STACK_BASE_PTR
SMP_STACK_BASE_PTR:
    .quad SMP_STACK_BASE_PHYS

// -----------------------------------------------------------------------------
// Boot-time BSS (low): page tables + boot stack
// -----------------------------------------------------------------------------
.section .bss.boot
.balign 4096
.global ttbr0_l0
ttbr0_l0:
    .skip 4096
.global ttbr0_l1
ttbr0_l1:
    .skip 4096
.global ttbr0_l2_ram
ttbr0_l2_ram:
    .skip 4096
.global ttbr1_l0
ttbr1_l0:
    .skip 4096
.global ttbr1_l1
ttbr1_l1:
    .skip 4096
.global ttbr1_l2_ram
ttbr1_l2_ram:
    .skip 4096

.balign 64
.global CPU_RELEASE_ADDR
CPU_RELEASE_ADDR:
    .skip 64   // 8 CPUs * 8 bytes

// TTBR0/TTBR1 physical addresses for secondary CPUs.
// On Parallels, the UEFI loader builds its own page tables (not boot.S's
// ttbr0_l0/ttbr1_l0). CPU 0's Rust code writes the actual TTBR values here
// before PSCI CPU_ON. Secondary CPUs read these instead of using ttbr0_l0.
.balign 8
.global SMP_TTBR0_PHYS
SMP_TTBR0_PHYS:
    .skip 8
.global SMP_TTBR1_PHYS
SMP_TTBR1_PHYS:
    .skip 8
.global SMP_MAIR_PHYS
SMP_MAIR_PHYS:
    .skip 8
.global SMP_TCR_PHYS
SMP_TCR_PHYS:
    .skip 8
.global SMP_STACK_BASE_PHYS
SMP_STACK_BASE_PHYS:
    .skip 8

.balign 16
.global __boot_stack_bottom
__boot_stack_bottom:
    .skip 65536
.global __boot_stack_top
__boot_stack_top:
