//! Userspace pointer validation and safe memory operations
//!
//! This module provides safe functions for reading and writing userspace memory
//! from kernel context, with proper validation to prevent:
//! - Reading/writing kernel memory via malicious userspace pointers
//! - Dereferencing unmapped addresses
//! - Integer overflow attacks in pointer arithmetic
//!
//! This module's copies, and the byte-buffer copies in `handlers.rs`, go
//! through `read_user_bytes` and `write_user_bytes`. They copy through a small
//! assembly routine whose user-access instructions the page-fault (x86_64) and
//! data-abort (aarch64) handlers recognise through `uaccess_fixup`: a fault
//! there that the handler cannot resolve as it would for a user-mode access
//! (a copy-on-write write, or user-stack growth) resumes at the routine's
//! fixup, so a bad pointer becomes EFAULT instead of a kernel fault.
//! On aarch64 the routine uses the unprivileged `ldtr`/`sttr` forms (and,
//! where the CPU has FEAT_MOPS, the copies whose user side is unprivileged),
//! so the page must also be readable or writable from EL0; on x86_64 CR0.WP
//! makes a write to a read-only page fault.

use super::plain_data::PlainData;
use super::SyscallResult;

// x86_64: one routine serves both directions. `rep movsb` is restartable, so a
// fault leaves RIP on it with RCX holding the bytes still to copy, which the
// copy's fault exit returns.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .pushsection .text.breenix_uaccess, "ax"
    .global breenix_uaccess_copy
    .global breenix_uaccess_insn
    .global breenix_uaccess_cmpxchg
    .global breenix_uaccess_cmpxchg_insn
    .global breenix_uaccess_load32
    .global breenix_uaccess_load32_insn
    .global breenix_uaccess_copy_fixup
    .global breenix_uaccess_fixup
// breenix_uaccess_copy(dst: RDI, src: RSI, len: RDX) -> RAX (the bytes not copied)
breenix_uaccess_copy:
    mov rcx, rdx
breenix_uaccess_insn:
    rep movsb
    xor eax, eax
    ret
// breenix_uaccess_cmpxchg(word: RDI user, expected: ESI, new: EDX)
//     -> RAX (0 = exchanged, 1 = faulted, 2 = the word held something else)
breenix_uaccess_cmpxchg:
    mov eax, esi
breenix_uaccess_cmpxchg_insn:
    lock cmpxchg dword ptr [rdi], edx
    setne al
    movzx eax, al
    add eax, eax
    ret
// breenix_uaccess_load32(word: RDI user, value: RSI kernel) -> RAX (0 = read, 1 = faulted)
breenix_uaccess_load32:
breenix_uaccess_load32_insn:
    mov eax, dword ptr [rdi]
    mov dword ptr [rsi], eax
    xor eax, eax
    ret
breenix_uaccess_copy_fixup:
    mov rax, rcx
    ret
breenix_uaccess_fixup:
    mov eax, 1
    ret
    .popsection
"#
);

// aarch64: the user side of each copy is a single unprivileged access, so only
// those instructions are recognised. A byte head aligns the kernel pointer;
// Normal memory permits the resulting unaligned user word accesses. Bound each
// word run by the end of the user page (4 KiB granule). Copy a crossing or
// faulting word byte by byte from its start. Both pointers and x2 (bytes left)
// advance only after a successful store, so the byte fixup returns the exact
// remainder.
//
// Copies of 64 bytes or more take a wide path first. The user side stays
// unprivileged, so EL0's permissions still decide each user access: a
// PROT_NONE page is mapped valid for EL1 (`anon_map::page_flags`), and a
// privileged pair access would read or write it where LDTR/STTR fault. One
// user word copies up to the next 8-byte user boundary (the first block copies
// its extra bytes again), or bytes do so within 8 bytes of a page edge, so no
// user word crosses a page; each iteration then moves 64 bytes as eight
// unprivileged user words and four kernel pairs (LDP/STP). The last 0..63
// bytes are one block ending at the copy's end, overlapping bytes already
// copied, when that block lies within one page; otherwise the narrow routine
// finishes. A fault on the head word resumes the byte head with the same
// registers. x16 holds the user address up to which the destination already
// holds the copy (the head word's 8 bytes, or the bytes the last block
// overlaps). A fault on a block's user word resumes the narrow routine at the
// later of x16 and the end of the block's words already stored (a read block
// stores after its loads; a write block has stored the words before the
// faulting one), which finishes the copy or stops at the exact first byte it
// cannot reach. The count returned therefore matches the bytes written, even
// when the buffer is revoked between the fault and the retry
// (tests/arm64_usercopy_test.py, `revoked`).
//
// Each block loop starts on a 64-byte line (`.p2align 6`), so a change to the
// text linked ahead of this section cannot move the loop within its cache line
// (DEV-247(2); tests/arm64_copy_loop_alignment_test.py checks the built
// kernel). The alignment padding follows an unconditional branch, so no copy
// executes it.
//
// With FEAT_MOPS the Rust callers use the forward-only copy instead, with
// unprivileged reads (CPYF*RT) or writes (CPYF*WT). A fault the handler cannot
// resolve, or a Memory Copy exception taken because the copy moved to a CPU
// using the other algorithm (Arm ARM, CPYFP* option A or B), resumes the narrow
// routine from the progress the CPY registers record: option A's main and
// epilogue hold minus the bytes left in Xn and the end addresses in Xd and Xs;
// option B, and a prologue fault in either option, hold the bytes left and the
// next addresses.
#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    r#"
    .pushsection .text.breenix_uaccess, "ax"
    .arch_extension mops
    .global breenix_uaccess_read
    .global breenix_uaccess_write
    .global breenix_uaccess_read_narrow
    .global breenix_uaccess_write_narrow
    .global breenix_uaccess_load_head
    .global breenix_uaccess_load_head8
    .global breenix_uaccess_load_head8_fixup
    .global breenix_uaccess_load_block
    .global breenix_uaccess_load_block_end
    .global breenix_uaccess_load_block_fixup
    .global breenix_uaccess_store_head
    .global breenix_uaccess_store_head8
    .global breenix_uaccess_store_head8_fixup
    .global breenix_uaccess_store_block
    .global breenix_uaccess_store_block_w1
    .global breenix_uaccess_store_block_w2
    .global breenix_uaccess_store_block_w3
    .global breenix_uaccess_store_block_w4
    .global breenix_uaccess_store_block_w5
    .global breenix_uaccess_store_block_w6
    .global breenix_uaccess_store_block_w7
    .global breenix_uaccess_store_block_fixup
    .global breenix_uaccess_read_mops
    .global breenix_uaccess_read_mops_start
    .global breenix_uaccess_read_mops_end
    .global breenix_uaccess_read_mops_resume
    .global breenix_uaccess_write_mops
    .global breenix_uaccess_write_mops_start
    .global breenix_uaccess_write_mops_end
    .global breenix_uaccess_write_mops_resume
    .global breenix_uaccess_load8
    .global breenix_uaccess_load8_fixup
    .global breenix_uaccess_load
    .global breenix_uaccess_store8
    .global breenix_uaccess_store8_fixup
    .global breenix_uaccess_store
    .global breenix_uaccess_cmpxchg
    .global breenix_uaccess_cmpxchg_load
    .global breenix_uaccess_cmpxchg_store
    .global breenix_uaccess_load32
    .global breenix_uaccess_load32_insn
    .global breenix_uaccess_copy_fixup
    .global breenix_uaccess_fixup
// breenix_uaccess_read(dst: x0 kernel, src: x1 user, len: x2) -> x0 (the bytes not copied)
breenix_uaccess_read:
    cmp x2, #64
    b.hs .Lread_wide
breenix_uaccess_read_narrow:
    cmp x2, #8
    b.lo .Lread_tail
    neg x4, x0
    and x4, x4, #7
    cbnz x4, .Lread_bytes
.Lread_chunk:
    and x4, x1, #0xfff
    mov x5, #4096
    sub x4, x5, x4
    cmp x4, x2
    csel x4, x4, x2, lo
    lsr x4, x4, #3
    cbz x4, .Lread_edge
.Lread_word:
breenix_uaccess_load8:
    ldtr x3, [x1]
    str x3, [x0], #8
    add x1, x1, #8
    sub x2, x2, #8
    subs x4, x4, #1
    b.ne .Lread_word
.Lread_edge:
    cmp x2, #8
    b.lo .Lread_tail
    tst x1, #0xfff
    b.eq .Lread_chunk
breenix_uaccess_load8_fixup:
    mov x4, #8
    b .Lread_bytes
.Lread_tail:
    mov x4, x2
    cbz x4, .Lread_done
.Lread_bytes:
breenix_uaccess_load:
    ldtrb w3, [x1]
    strb w3, [x0], #1
    add x1, x1, #1
    sub x2, x2, #1
    subs x4, x4, #1
    b.ne .Lread_bytes
    cmp x2, #8
    b.hs .Lread_chunk
    cbnz x2, .Lread_tail
.Lread_done:
    mov x0, #0
    ret
.Lread_wide:
    mov x16, x1
    ands x4, x1, #7
    b.eq .Lread_block
    mov x5, #8
    sub x4, x5, x4
    and x5, x1, #0xfff
    cmp x5, #0xff8
    b.hi .Lread_head
breenix_uaccess_load_head8:
    ldtr x3, [x1]
    str x3, [x0]
    add x16, x1, #8
    add x0, x0, x4
    add x1, x1, x4
    sub x2, x2, x4
    b .Lread_more
breenix_uaccess_load_head8_fixup:
.Lread_head:
breenix_uaccess_load_head:
    ldtrb w3, [x1]
    strb w3, [x0], #1
    add x1, x1, #1
    sub x2, x2, #1
    subs x4, x4, #1
    b.ne .Lread_head
.Lread_more:
    cmp x2, #64
    b.hs .Lread_block
    b .Lread_last
    .p2align 6
.Lread_block:
breenix_uaccess_load_block:
    ldtr x3, [x1]
    ldtr x4, [x1, #8]
    ldtr x5, [x1, #16]
    ldtr x6, [x1, #24]
    ldtr x7, [x1, #32]
    ldtr x8, [x1, #40]
    ldtr x9, [x1, #48]
    ldtr x10, [x1, #56]
breenix_uaccess_load_block_end:
    stp x3, x4, [x0]
    stp x5, x6, [x0, #16]
    stp x7, x8, [x0, #32]
    stp x9, x10, [x0, #48]
    add x0, x0, #64
    add x1, x1, #64
    sub x2, x2, #64
    cmp x2, #64
    b.hs .Lread_block
// The last 0..63 bytes: one block ending at the copy's end, overlapping bytes
// already copied, when that block lies within one page. Otherwise the narrow
// routine finishes from the end of what is already copied (the fix-up below).
.Lread_last:
    cbz x2, .Lread_done
    sub x4, x2, #64
    add x5, x1, x4
    and x5, x5, #0xfff
    cmp x5, #0xfc0
    b.hi breenix_uaccess_load_block_fixup
    cmp x1, x16
    csel x16, x1, x16, hi
    add x1, x1, x4
    add x0, x0, x4
    mov x2, #64
    b .Lread_block
// A fault on a block's user word: the block's loaded words are not yet in the
// kernel buffer, which holds the user bytes up to x16 (the head word's, or the
// bytes the last block overlaps) or up to the block's start. The narrow
// routine resumes at the later of the two.
breenix_uaccess_load_block_fixup:
    cmp x16, x1
    csel x3, x16, x1, hi
    sub x3, x3, x1
    add x0, x0, x3
    add x1, x1, x3
    sub x2, x2, x3
    b breenix_uaccess_read_narrow
// breenix_uaccess_read_mops(dst: x0 kernel, src: x1 user, len: x2) -> x0 (the bytes not copied)
breenix_uaccess_read_mops:
breenix_uaccess_read_mops_start:
    cpyfprt [x0]!, [x1]!, x2!
    cpyfmrt [x0]!, [x1]!, x2!
    cpyfert [x0]!, [x1]!, x2!
breenix_uaccess_read_mops_end:
    mov x0, #0
    ret
breenix_uaccess_read_mops_resume:
    tbz x2, #63, breenix_uaccess_read_narrow
    add x0, x0, x2
    add x1, x1, x2
    neg x2, x2
    b breenix_uaccess_read_narrow
// breenix_uaccess_write(dst: x0 user, src: x1 kernel, len: x2) -> x0 (the bytes not copied)
breenix_uaccess_write:
    cmp x2, #64
    b.hs .Lwrite_wide
breenix_uaccess_write_narrow:
    cmp x2, #8
    b.lo .Lwrite_tail
    neg x4, x1
    and x4, x4, #7
    cbnz x4, .Lwrite_bytes
.Lwrite_chunk:
    and x4, x0, #0xfff
    mov x5, #4096
    sub x4, x5, x4
    cmp x4, x2
    csel x4, x4, x2, lo
    lsr x4, x4, #3
    cbz x4, .Lwrite_edge
.Lwrite_word:
    ldr x3, [x1]
breenix_uaccess_store8:
    sttr x3, [x0]
    add x0, x0, #8
    add x1, x1, #8
    sub x2, x2, #8
    subs x4, x4, #1
    b.ne .Lwrite_word
.Lwrite_edge:
    cmp x2, #8
    b.lo .Lwrite_tail
    tst x0, #0xfff
    b.eq .Lwrite_chunk
breenix_uaccess_store8_fixup:
    mov x4, #8
    b .Lwrite_bytes
.Lwrite_tail:
    mov x4, x2
    cbz x4, .Lwrite_done
.Lwrite_bytes:
    ldrb w3, [x1]
breenix_uaccess_store:
    sttrb w3, [x0]
    add x0, x0, #1
    add x1, x1, #1
    sub x2, x2, #1
    subs x4, x4, #1
    b.ne .Lwrite_bytes
    cmp x2, #8
    b.hs .Lwrite_chunk
    cbnz x2, .Lwrite_tail
.Lwrite_done:
    mov x0, #0
    ret
.Lwrite_wide:
    mov x16, x0
    ands x4, x0, #7
    b.eq .Lwrite_block
    mov x5, #8
    sub x4, x5, x4
    and x5, x0, #0xfff
    cmp x5, #0xff8
    b.hi .Lwrite_head
    ldr x3, [x1]
breenix_uaccess_store_head8:
    sttr x3, [x0]
    add x16, x0, #8
    add x0, x0, x4
    add x1, x1, x4
    sub x2, x2, x4
    b .Lwrite_more
breenix_uaccess_store_head8_fixup:
.Lwrite_head:
    ldrb w3, [x1]
breenix_uaccess_store_head:
    sttrb w3, [x0]
    add x0, x0, #1
    add x1, x1, #1
    sub x2, x2, #1
    subs x4, x4, #1
    b.ne .Lwrite_head
.Lwrite_more:
    cmp x2, #64
    b.hs .Lwrite_block
    b .Lwrite_last
    .p2align 6
.Lwrite_block:
    ldp x3, x4, [x1]
    ldp x5, x6, [x1, #16]
    ldp x7, x8, [x1, #32]
    ldp x9, x10, [x1, #48]
breenix_uaccess_store_block:
    sttr x3, [x0]
breenix_uaccess_store_block_w1:
    sttr x4, [x0, #8]
breenix_uaccess_store_block_w2:
    sttr x5, [x0, #16]
breenix_uaccess_store_block_w3:
    sttr x6, [x0, #24]
breenix_uaccess_store_block_w4:
    sttr x7, [x0, #32]
breenix_uaccess_store_block_w5:
    sttr x8, [x0, #40]
breenix_uaccess_store_block_w6:
    sttr x9, [x0, #48]
breenix_uaccess_store_block_w7:
    sttr x10, [x0, #56]
    add x0, x0, #64
    add x1, x1, #64
    sub x2, x2, #64
    cmp x2, #64
    b.hs .Lwrite_block
// The last 0..63 bytes: one block ending at the copy's end, overlapping bytes
// already copied, when that block lies within one page. Otherwise the narrow
// routine finishes from the end of what is already written (the table's
// entry 0 below).
.Lwrite_last:
    cbz x2, .Lwrite_done
    sub x4, x2, #64
    add x5, x0, x4
    and x5, x5, #0xfff
    cmp x5, #0xfc0
    b.hi breenix_uaccess_store_block_fixup
    cmp x0, x16
    csel x16, x0, x16, hi
    add x0, x0, x4
    add x1, x1, x4
    mov x2, #64
    b .Lwrite_block
// A fault on a block's user word k: the block's words 0..k-1 are written, and
// the user buffer already holds the copy up to x16 (the head word's bytes, or
// the bytes the last block overlaps). Entry k of this table, two instructions
// each, resumes the narrow routine at the later of the two ends.
breenix_uaccess_store_block_fixup:
    mov x17, #0
    b .Lwrite_block_resume
    mov x17, #8
    b .Lwrite_block_resume
    mov x17, #16
    b .Lwrite_block_resume
    mov x17, #24
    b .Lwrite_block_resume
    mov x17, #32
    b .Lwrite_block_resume
    mov x17, #40
    b .Lwrite_block_resume
    mov x17, #48
    b .Lwrite_block_resume
    mov x17, #56
.Lwrite_block_resume:
    add x17, x0, x17
    cmp x17, x16
    csel x17, x17, x16, hi
    sub x17, x17, x0
    add x0, x0, x17
    add x1, x1, x17
    sub x2, x2, x17
    b breenix_uaccess_write_narrow
// breenix_uaccess_write_mops(dst: x0 user, src: x1 kernel, len: x2) -> x0 (the bytes not copied)
breenix_uaccess_write_mops:
breenix_uaccess_write_mops_start:
    cpyfpwt [x0]!, [x1]!, x2!
    cpyfmwt [x0]!, [x1]!, x2!
    cpyfewt [x0]!, [x1]!, x2!
breenix_uaccess_write_mops_end:
    mov x0, #0
    ret
breenix_uaccess_write_mops_resume:
    tbz x2, #63, breenix_uaccess_write_narrow
    add x0, x0, x2
    add x1, x1, x2
    neg x2, x2
    b breenix_uaccess_write_narrow
// breenix_uaccess_cmpxchg(word: x0 user, expected: w1, new: w2)
//     -> x0 (0 = exchanged, 1 = faulted, 2 = the word held something else, or
//     lost its reservation). It never tries again itself: user stores to the
//     reserved granule could keep it here for as long as they go on.
// The exclusive pair runs with EL1's permissions (PAN is clear); the caller
// reads the word through the unprivileged routine first.
breenix_uaccess_cmpxchg:
breenix_uaccess_cmpxchg_load:
    ldaxr w4, [x0]
    cmp w4, w1
    b.ne 10f
breenix_uaccess_cmpxchg_store:
    stlxr w5, w2, [x0]
    lsl w0, w5, #1
    ret
10:
    clrex
    mov x0, #2
    ret
// breenix_uaccess_load32(word: x0 user, value: x1 kernel) -> x0 (0 = read, 1 = faulted)
breenix_uaccess_load32:
breenix_uaccess_load32_insn:
    ldtr w2, [x0]
    str w2, [x1]
    mov x0, #0
    ret
breenix_uaccess_copy_fixup:
    mov x0, x2
    ret
breenix_uaccess_fixup:
    mov x0, #1
    ret
    .popsection
"#
);

extern "C" {
    #[cfg(target_arch = "x86_64")]
    fn breenix_uaccess_copy(dst: *mut u8, src: *const u8, len: usize) -> usize;
    #[cfg(target_arch = "x86_64")]
    static breenix_uaccess_insn: u8;
    #[cfg(target_arch = "aarch64")]
    fn breenix_uaccess_read(dst: *mut u8, src: *const u8, len: usize) -> usize;
    #[cfg(target_arch = "aarch64")]
    fn breenix_uaccess_write(dst: *mut u8, src: *const u8, len: usize) -> usize;
    #[cfg(target_arch = "aarch64")]
    fn breenix_uaccess_read_mops(dst: *mut u8, src: *const u8, len: usize) -> usize;
    #[cfg(target_arch = "aarch64")]
    fn breenix_uaccess_write_mops(dst: *mut u8, src: *const u8, len: usize) -> usize;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_load_head: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_load_head8: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_load_head8_fixup: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_load_block: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_load_block_end: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_load_block_fixup: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_head: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_head8: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_head8_fixup: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_block: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_block_w1: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_block_w2: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_block_w3: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_block_w4: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_block_w5: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_block_w6: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_block_w7: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store_block_fixup: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_read_mops_start: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_write_mops_start: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_read_mops_end: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_read_mops_resume: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_write_mops_end: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_write_mops_resume: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_load8: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_load8_fixup: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_load: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store8: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store8_fixup: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_store: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_cmpxchg_load: u8;
    #[cfg(target_arch = "aarch64")]
    static breenix_uaccess_cmpxchg_store: u8;
    #[cfg(target_arch = "x86_64")]
    static breenix_uaccess_cmpxchg_insn: u8;
    fn breenix_uaccess_cmpxchg(word: *mut u32, expected: u32, new: u32) -> usize;
    static breenix_uaccess_load32_insn: u8;
    fn breenix_uaccess_load32(word: *const u32, value: *mut u32) -> usize;
    static breenix_uaccess_copy_fixup: u8;
    static breenix_uaccess_fixup: u8;
}

/// Where a kernel-mode fault at `pc` on address `addr` resumes, if `pc` is one
/// of the user-copy routine's user-access instructions and `addr` is a user
/// address. Called from the fault handlers: no locks, no allocation, no output.
pub fn uaccess_fixup(pc: u64, addr: u64) -> Option<u64> {
    if addr >= crate::memory::layout::USER_STACK_REGION_END {
        return None;
    }
    // A word fault resumes at the byte loop with the same pointers and count.
    // A wide block's word fault resumes the narrow routine at the end of what
    // the copy has written, and a FEAT_MOPS copy's fault at the progress its
    // registers hold.
    #[cfg(target_arch = "aarch64")]
    {
        if pc == core::ptr::addr_of!(breenix_uaccess_load8) as u64 {
            return Some(core::ptr::addr_of!(breenix_uaccess_load8_fixup) as u64);
        }
        if pc == core::ptr::addr_of!(breenix_uaccess_store8) as u64 {
            return Some(core::ptr::addr_of!(breenix_uaccess_store8_fixup) as u64);
        }
        if pc == core::ptr::addr_of!(breenix_uaccess_load_head8) as u64 {
            return Some(core::ptr::addr_of!(breenix_uaccess_load_head8_fixup) as u64);
        }
        if pc == core::ptr::addr_of!(breenix_uaccess_store_head8) as u64 {
            return Some(core::ptr::addr_of!(breenix_uaccess_store_head8_fixup) as u64);
        }
        let load_block = core::ptr::addr_of!(breenix_uaccess_load_block) as u64;
        if pc >= load_block && pc < core::ptr::addr_of!(breenix_uaccess_load_block_end) as u64 {
            return Some(core::ptr::addr_of!(breenix_uaccess_load_block_fixup) as u64);
        }
        let store_words = [
            core::ptr::addr_of!(breenix_uaccess_store_block),
            core::ptr::addr_of!(breenix_uaccess_store_block_w1),
            core::ptr::addr_of!(breenix_uaccess_store_block_w2),
            core::ptr::addr_of!(breenix_uaccess_store_block_w3),
            core::ptr::addr_of!(breenix_uaccess_store_block_w4),
            core::ptr::addr_of!(breenix_uaccess_store_block_w5),
            core::ptr::addr_of!(breenix_uaccess_store_block_w6),
            core::ptr::addr_of!(breenix_uaccess_store_block_w7),
        ];
        if let Some(word) = store_words.iter().position(|&insn| pc == insn as u64) {
            // The fix-up table's entries are two instructions (8 bytes) each.
            let table = core::ptr::addr_of!(breenix_uaccess_store_block_fixup) as u64;
            return Some(table + 8 * word as u64);
        }
        if let Some(resume) = uaccess_mops_resume(pc) {
            return Some(resume);
        }
    }
    // Only the addresses of these assembly labels are taken. A copy's fault
    // exit returns the bytes it did not copy; the others return 1.
    #[cfg(target_arch = "x86_64")]
    let copies = [core::ptr::addr_of!(breenix_uaccess_insn)];
    #[cfg(target_arch = "x86_64")]
    let others = [
        core::ptr::addr_of!(breenix_uaccess_cmpxchg_insn),
        core::ptr::addr_of!(breenix_uaccess_load32_insn),
    ];
    #[cfg(target_arch = "aarch64")]
    let copies = [
        core::ptr::addr_of!(breenix_uaccess_load),
        core::ptr::addr_of!(breenix_uaccess_store),
        core::ptr::addr_of!(breenix_uaccess_load_head),
        core::ptr::addr_of!(breenix_uaccess_store_head),
    ];
    #[cfg(target_arch = "aarch64")]
    let others = [
        core::ptr::addr_of!(breenix_uaccess_cmpxchg_load),
        core::ptr::addr_of!(breenix_uaccess_cmpxchg_store),
        core::ptr::addr_of!(breenix_uaccess_load32_insn),
    ];
    if copies.iter().any(|&insn| pc == insn as u64) {
        Some(core::ptr::addr_of!(breenix_uaccess_copy_fixup) as u64)
    } else if others.iter().any(|&insn| pc == insn as u64) {
        Some(core::ptr::addr_of!(breenix_uaccess_fixup) as u64)
    } else {
        None
    }
}

/// Where a copy resumes if `pc` is one of the FEAT_MOPS copy instructions:
/// for a fault there (`uaccess_fixup`), and for the Memory Copy exception
/// (EC 0x27) or an undefined-instruction exception taken there, which a copy
/// that moved to a CPU using the other algorithm, or lacking FEAT_MOPS, raises.
/// Called from the exception handlers: no locks, no allocation, no output.
#[cfg(target_arch = "aarch64")]
pub fn uaccess_mops_resume(pc: u64) -> Option<u64> {
    let copies = [
        (
            core::ptr::addr_of!(breenix_uaccess_read_mops_start),
            core::ptr::addr_of!(breenix_uaccess_read_mops_end),
            core::ptr::addr_of!(breenix_uaccess_read_mops_resume),
        ),
        (
            core::ptr::addr_of!(breenix_uaccess_write_mops_start),
            core::ptr::addr_of!(breenix_uaccess_write_mops_end),
            core::ptr::addr_of!(breenix_uaccess_write_mops_resume),
        ),
    ];
    copies
        .into_iter()
        .find(|&(start, end, _)| pc >= start as u64 && pc < end as u64)
        .map(|(_, _, resume)| resume as u64)
}

/// Whether copies of 64 bytes or more use FEAT_MOPS. Each CPU reports its
/// ID_AA64ISAR2_EL1.MOPS field as it comes online: the boot CPU's sets this,
/// and a CPU without the feature clears it for good.
#[cfg(target_arch = "aarch64")]
static UACCESS_MOPS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
#[cfg(target_arch = "aarch64")]
const MOPS_SEEN: u8 = 1;
#[cfg(target_arch = "aarch64")]
const MOPS_ABSENT: u8 = 2;

/// The copies of at least this many bytes take the wide paths.
#[cfg(target_arch = "aarch64")]
const WIDE_COPY: usize = 64;

/// Record this CPU's copy features (ID_AA64ISAR2_EL1.MOPS, bits [19:16];
/// Arm ARM: 0b0001 means the CPY* and SET* instructions are implemented).
/// Each CPU calls this once as it comes online.
#[cfg(target_arch = "aarch64")]
pub fn note_cpu_copy_features() {
    let isar2: u64;
    // SAFETY: ID_AA64ISAR2_EL1 is in the ID register space, whose unallocated
    // encodings read as 0 on CPUs that predate it (Arm ARM, RAZ ID registers).
    unsafe {
        core::arch::asm!("mrs {}, s3_0_c0_c6_2", out(reg) isar2, options(nomem, nostack, preserves_flags));
    }
    let bit = if (isar2 >> 16) & 0xf != 0 { MOPS_SEEN } else { MOPS_ABSENT };
    UACCESS_MOPS.fetch_or(bit, core::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn use_mops(len: usize) -> bool {
    len >= WIDE_COPY && UACCESS_MOPS.load(core::sync::atomic::Ordering::Relaxed) == MOPS_SEEN
}

/// Copy `len` bytes from user address `src` into the kernel buffer `dst`. The
/// user pointer needs no particular alignment.
///
/// `Err(14)` (EFAULT) if the range is not a legitimate user range, or any byte
/// of it is unmapped or not readable by the process.
pub fn read_user_bytes(dst: *mut u8, src: u64, len: usize) -> Result<(), u64> {
    if len == 0 {
        return Ok(());
    }
    if src == 0 || !crate::memory::layout::is_valid_user_range(src, len) {
        return Err(14); // EFAULT
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    {
        crate::profile::tally(crate::profile::TALLY_UACCESS);
        crate::profile::tally_add(crate::profile::TALLY_UACCESS_BYTES, len as u64);
    }
    // SAFETY: `dst` is a kernel buffer of `len` bytes owned by the caller; the
    // user side faults into the routine's fault exit rather than the kernel.
    #[cfg(target_arch = "x86_64")]
    let left = unsafe { breenix_uaccess_copy(dst, src as *const u8, len) };
    #[cfg(target_arch = "aarch64")]
    let left = unsafe {
        if use_mops(len) {
            breenix_uaccess_read_mops(dst, src as *const u8, len)
        } else {
            breenix_uaccess_read(dst, src as *const u8, len)
        }
    };
    if left == 0 {
        Ok(())
    } else {
        Err(14) // EFAULT
    }
}

/// Copy `len` bytes from the kernel buffer `src` to user address `dst`.
///
/// `Err(14)` (EFAULT) if the range is not a legitimate user range, or any byte
/// of it is unmapped or not writable by the process. A copy-on-write page is
/// copied by the fault handler and the write goes ahead. A fault part way
/// through leaves the bytes before it written.
pub fn write_user_bytes(dst: u64, src: *const u8, len: usize) -> Result<(), u64> {
    if write_user_prefix(dst, src, len) == len {
        Ok(())
    } else {
        Err(14) // EFAULT
    }
}

/// Set, per CPU, while `write_user_bytes_nofault` copies: a fault the
/// address space cannot resolve at once takes the copy's fault exit.
static NOFAULT: [core::sync::atomic::AtomicBool; crate::task::scheduler::MAX_CPUS] =
    [const { core::sync::atomic::AtomicBool::new(false) }; crate::task::scheduler::MAX_CPUS];

/// `write_user_bytes` for a caller with interrupts masked that cannot wait:
/// signal-frame writes on the return to user mode (E2.8). A fault the
/// address space resolves without waiting -- copy-on-write, a stack page not
/// grown yet, a first touch -- is resolved under its locks as for any user
/// copy, and the copy goes on. A fault that finds the mapping lock busy
/// past its bounded try, or one no mapping resolves, ends the copy with EFAULT,
/// the bytes before it written, and the caller takes its failure path.
pub fn write_user_bytes_nofault(dst: u64, src: *const u8, len: usize) -> Result<(), u64> {
    let flag = &NOFAULT[crate::task::scheduler::current_cpu()];
    flag.store(true, core::sync::atomic::Ordering::Relaxed);
    let result = write_user_bytes(dst, src, len);
    flag.store(false, core::sync::atomic::Ordering::Relaxed);
    result
}

/// Whether this CPU is inside `write_user_bytes_nofault`. Called from the
/// page fault handler: no locks, no allocation, no output.
pub fn uaccess_nofault() -> bool {
    NOFAULT
        .get(crate::task::scheduler::current_cpu())
        .is_some_and(|flag| flag.load(core::sync::atomic::Ordering::Relaxed))
}

/// Copy up to `len` bytes from the kernel buffer `src` to user address `dst`,
/// stopping at the first byte the process cannot write, and return how many
/// were written (Linux's copy_to_user reports the rest): `len` when all were,
/// none when the range is not a legitimate user range. A copy-on-write page is
/// copied by the fault handler and the write goes ahead.
pub fn write_user_prefix(dst: u64, src: *const u8, len: usize) -> usize {
    if len == 0 || dst == 0 || !crate::memory::layout::is_valid_user_range(dst, len) {
        return 0;
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    {
        crate::profile::tally(crate::profile::TALLY_UACCESS);
        crate::profile::tally_add(crate::profile::TALLY_UACCESS_BYTES, len as u64);
    }
    let mut done = 0;
    loop {
        let (to, left) = (dst + done as u64, len - done);
        // SAFETY: `src` is a kernel buffer of `len` bytes owned by the caller, and
        // `done` of them are copied; the user side faults into the routine's fault
        // exit rather than the kernel.
        #[cfg(target_arch = "x86_64")]
        let left = unsafe { breenix_uaccess_copy(to as *mut u8, src.add(done), left) };
        #[cfg(target_arch = "aarch64")]
        let left = unsafe {
            if use_mops(left) {
                breenix_uaccess_write_mops(to as *mut u8, src.add(done), left)
            } else {
                breenix_uaccess_write(to as *mut u8, src.add(done), left)
            }
        };
        done = len - left;
        if left == 0 {
            return len;
        }
        // SAFETY: the rest of the caller's buffer.
        let rest = unsafe { core::slice::from_raw_parts(src.add(done), left) };
        let stored = crate::memory::file_map::store_unwaited(dst + done as u64, rest);
        done += stored;
        if stored == 0 || done == len {
            return done;
        }
    }
}

/// Atomically replace the user word at `word` with `new` if it holds
/// `expected`: whether it did. It can also fail because another store came
/// between, so a caller that needs the exchange reads the word again and
/// retries where it can be interrupted. `Err(14)` (EFAULT) if the word is not
/// a legitimate, aligned user word or its page cannot be read and written. A
/// copy-on-write page is copied by the fault handler and the access retried.
pub fn cmpxchg_user_u32(word: u64, expected: u32, new: u32) -> Result<bool, u64> {
    if word % 4 != 0 {
        return Err(14); // EFAULT
    }
    // Readable by the process itself: the exchange below uses the kernel's
    // own permissions on aarch64.
    copy_from_user::<u32>(word as *const u32)?;
    // SAFETY: the routine accesses only the word, which the check above found
    // in the user range; a fault there takes its fault exit.
    match unsafe { breenix_uaccess_cmpxchg(word as *mut u32, expected, new) } {
        0 => Ok(true),
        1 => Err(14), // EFAULT
        _ => Ok(false),
    }
}

/// Read the aligned user word at `word` in one access, so a concurrent store
/// is seen whole or not at all (`copy_from_user` copies bytes). `Err(14)`
/// (EFAULT) if it is not a legitimate, aligned user word or its page cannot be
/// read.
pub fn read_user_u32(word: u64) -> Result<u32, u64> {
    if word % 4 != 0 {
        return Err(14); // EFAULT
    }
    validate_user_ptr_read(word as *const u32)?;
    let mut value = 0u32;
    // SAFETY: `value` is a kernel word; the user side faults into the
    // routine's fault exit rather than the kernel.
    let faulted = unsafe { breenix_uaccess_load32(word as *const u32, &mut value) };
    if faulted == 0 {
        Ok(value)
    } else {
        Err(14) // EFAULT
    }
}

/// Validate that a userspace pointer is safe to read from
///
/// # Arguments
/// * `ptr` - The pointer to validate
///
/// # Returns
/// * `Ok(())` if the pointer is valid
/// * `Err(14)` (EFAULT) if the pointer is invalid
///
/// # Validation Checks
/// 1. Pointer is not null
/// 2. Pointer is within userspace address range
/// 3. Pointer + size doesn't overflow or cross into kernel space
pub fn validate_user_ptr_read<T>(ptr: *const T) -> Result<(), u64> {
    let addr = ptr as u64;
    let size = core::mem::size_of::<T>() as usize;

    // Check for null pointer
    if ptr.is_null() {
        return Err(14); // EFAULT
    }

    // Validate against the closed allow-list of legitimate userspace regions
    // (code/data, mmap, stack), not merely "somewhere below USER_SPACE_END".
    // On x86_64, USER_SPACE_END alone is not a safe bound: it also covers
    // the kernel's own mapped PIE image and heap, which
    // ProcessPageTable::new copies (without USER_ACCESSIBLE) into every
    // process's page table, so a kernel-mode read/write of an address there
    // still succeeds even though userspace itself could never fault it in.
    // See memory::layout::is_valid_user_range's doc comment (#729 review
    // finding B4, and the same root cause found here while fixing it).
    if !crate::memory::layout::is_valid_user_range(addr, size) {
        return Err(14); // EFAULT
    }

    Ok(())
}

/// Validate that a userspace pointer is safe to write to
///
/// # Arguments
/// * `ptr` - The pointer to validate
///
/// # Returns
/// * `Ok(())` if the pointer is valid
/// * `Err(14)` (EFAULT) if the pointer is invalid
///
/// # Validation Checks
/// Same as validate_user_ptr_read. Currently we don't distinguish between
/// read and write permissions, but this function is provided for semantic
/// clarity and future extensibility (e.g., checking page write permissions).
pub fn validate_user_ptr_write<T>(ptr: *mut T) -> Result<(), u64> {
    // For now, same validation as read
    validate_user_ptr_read(ptr as *const T)
}

/// Safely copy data from userspace to kernel
///
/// # Arguments
/// * `ptr` - Userspace pointer to read from
///
/// # Returns
/// * `Ok(value)` if the read succeeded
/// * `Err(14)` (EFAULT) if the pointer is invalid
///
/// # Safety
/// This function validates the pointer before reading, making it safe to use
/// with untrusted userspace pointers.
pub fn copy_from_user<T: PlainData>(ptr: *const T) -> Result<T, u64> {
    // Validate the pointer first
    validate_user_ptr_read(ptr)?;

    // The fault-tolerant copy accepts any alignment and returns EFAULT for
    // an unmapped or unreadable page.
    let mut value = core::mem::MaybeUninit::<T>::uninit();
    read_user_bytes(
        value.as_mut_ptr() as *mut u8,
        ptr as u64,
        core::mem::size_of::<T>(),
    )?;
    // SAFETY: every byte of `value` was just written, and any bytes are a value of a `PlainData` type.
    Ok(unsafe { value.assume_init() })
}

/// Safely copy data from kernel to userspace
///
/// # Arguments
/// * `ptr` - Userspace pointer to write to
/// * `value` - Value to write
///
/// # Returns
/// * `Ok(())` if the write succeeded
/// * `Err(14)` (EFAULT) if the pointer is invalid
///
/// # Safety
/// This function validates the pointer before writing, making it safe to use
/// with untrusted userspace pointers.
pub fn copy_to_user<T: Copy>(ptr: *mut T, value: &T) -> Result<(), u64> {
    // Validate the pointer first
    validate_user_ptr_write(ptr)?;

    // The fault-tolerant copy accepts any alignment and returns EFAULT for
    // an unmapped or read-only page.
    write_user_bytes(
        ptr as u64,
        value as *const T as *const u8,
        core::mem::size_of::<T>(),
    )
}

/// Convert a validation error to a SyscallResult
#[inline]
#[allow(dead_code)]
pub fn to_syscall_result(result: Result<(), u64>) -> SyscallResult {
    match result {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// Maximum path length for copy_cstr_from_user
const MAX_PATH_LEN: usize = 4096;

/// Validate a user buffer with explicit length
///
/// # Arguments
/// * `ptr` - Start of the buffer
/// * `len` - Length of the buffer in bytes
///
/// # Returns
/// * `Ok(())` if the buffer is valid
/// * `Err(14)` (EFAULT) if the buffer is invalid
#[allow(dead_code)] // Part of userspace pointer validation API
pub fn validate_user_buffer(ptr: *const u8, len: usize) -> Result<(), u64> {
    let addr = ptr as u64;

    // Check for null pointer
    if ptr.is_null() {
        return Err(14); // EFAULT
    }

    // Validate against the closed allow-list of legitimate userspace regions
    // -- see validate_user_ptr_read's comment above for why the old
    // USER_SPACE_END-only bound was unsafe on x86_64 (#729 review finding
    // B4).
    if !crate::memory::layout::is_valid_user_range(addr, len) {
        return Err(14); // EFAULT
    }

    Ok(())
}

/// Copy a C-style null-terminated string from userspace
///
/// Reads bytes from userspace until a null terminator is found or
/// MAX_PATH_LEN is reached. Returns the string as a Rust String.
///
/// # Arguments
/// * `ptr` - Pointer to the start of the string in userspace
///
/// # Returns
/// * `Ok(String)` containing the copied string (without null terminator)
/// * `Err(14)` (EFAULT) if the pointer is invalid
/// * `Err(36)` (ENAMETOOLONG) if the string exceeds MAX_PATH_LEN
///
/// # Safety
/// This function validates each byte's address before reading.
pub fn copy_cstr_from_user(ptr: u64) -> Result<alloc::string::String, u64> {
    alloc::string::String::from_utf8(copy_path_bytes_from_user(ptr)?).map_err(|_| 22)
}

/// Copy a POSIX pathname without imposing a text encoding (`user_path`).
pub fn copy_path_bytes_from_user(ptr: u64) -> Result<alloc::vec::Vec<u8>, u64> {
    super::user_path::copy_path(&mut KernelUser, ptr, MAX_PATH_LEN)
}

/// memfd_create(2): EINVAL for a name longer than 249 bytes.
pub(super) fn copy_memfd_name(ptr: u64) -> Result<alloc::vec::Vec<u8>, u64> {
    super::user_path::copy_path(&mut KernelUser, ptr, 250)
        .map_err(|e| if e == super::user_path::ENAMETOOLONG { super::errno::EINVAL as u64 } else { e })
}

pub(super) fn copy_xattr_name(ptr: u64) -> Result<alloc::vec::Vec<u8>, u64> {
    super::user_path::copy_path(&mut KernelUser, ptr, crate::fs::vfs::xattr::NAME_MAX + 1)
        .map_err(|e| if e == super::user_path::ENAMETOOLONG { super::errno::ERANGE as u64 } else { e })
}

pub(crate) fn copy_path_inline_from_user(
    ptr: u64,
    inline: &mut [u8; super::user_path::RUN],
) -> Result<alloc::borrow::Cow<'_, [u8]>, u64> {
    super::user_path::copy_path_inline(&mut KernelUser, ptr, MAX_PATH_LEN, inline)
}

/// The calling process's memory, through the closed allow-list of legitimate
/// user regions (see validate_user_ptr_read's comment above, #729 review
/// finding B4) and the fault-tolerant copy.
struct KernelUser;

impl super::user_path::UserSource for KernelUser {
    fn valid(&self, addr: u64, len: usize) -> bool {
        crate::memory::layout::is_valid_user_range(addr, len)
    }

    unsafe fn read(&mut self, dst: *mut u8, addr: u64, len: usize) -> Result<(), u64> {
        read_user_bytes(dst, addr, len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_null_pointer_rejected() {
        let ptr: *const u64 = core::ptr::null();
        assert!(validate_user_ptr_read(ptr).is_err());
    }

    #[test]
    fn test_kernel_address_rejected() {
        // Address in kernel space
        let ptr: *const u64 = 0x0000_8000_0000_0000 as *const u64;
        assert!(validate_user_ptr_read(ptr).is_err());
    }

    #[test]
    fn test_overflow_rejected() {
        // Address that would overflow when adding sizeof(u64)
        let ptr: *const u64 = (u64::MAX - 4) as *const u64;
        assert!(validate_user_ptr_read(ptr).is_err());
    }

    #[test]
    fn test_valid_userspace_address() {
        // Valid userspace address -- inside the code/data region
        // (USERSPACE_BASE..USERSPACE_CODE_DATA_END), which is where a
        // process's own code/data/brk-heap lives.
        let ptr: *const u64 = crate::memory::layout::USERSPACE_BASE as *const u64;
        assert!(validate_user_ptr_read(ptr).is_ok());
    }

    #[test]
    fn test_kernel_pie_candidate_rejected() {
        // #729 review finding B4: both observed x86_64 kernel PIE bases
        // (see gdb_chat.py's KERNEL_BASE_X86 comment) must be refused, not
        // merely "somewhere below the old USER_SPACE_END bound".
        assert!(validate_user_ptr_read(0x0000_0080_0000_0000u64 as *const u64).is_err());
        assert!(validate_user_ptr_read(0x0000_0100_0000_0000u64 as *const u64).is_err());
    }

    #[test]
    fn test_kernel_heap_rejected() {
        // A block above a page, which the span window holds (E1-9).
        let block = alloc::vec![0u64; 1024];
        assert!(validate_user_ptr_read(block.as_ptr()).is_err());
        assert!(
            validate_user_ptr_read(crate::memory::heap::HEAP_REGION_START as *const u64).is_err()
        );
    }

    #[test]
    fn test_boundary_case() {
        // Address right at the edge of the stack region (should fail - a
        // u64 read here would cross out of the allow-listed range).
        let ptr: *const u64 = (crate::memory::layout::USER_STACK_REGION_END - 4) as *const u64;
        assert!(validate_user_ptr_read(ptr).is_err());
    }
}
