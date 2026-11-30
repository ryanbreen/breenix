// AArch64 memcpy, memmove and memset for the kernel (gap plan F2, §4 M1).
//
// Written from the Arm Architecture Reference Manual: LDP/STP and LDR/STR
// (immediate, pre- and post-index), LSLV/LSRV, which use only bits [5:0] of the
// shift register, DC ZVA and DCZID_EL0.
//
// Every load and store is aligned to its own size: bytes, 8-byte words, and
// 16-byte pairs at 8-byte-aligned addresses. The kernel builds with
// +strict-align, and these routines stay correct with SCTLR_EL1.A set. When
// the source and destination differ in alignment modulo 8, the source is read
// as aligned words, and each stored word is merged from two of them with
// shifts. A word is loaded only if it holds at least one byte of the source,
// so no load touches a page that the source does not.
//
// The routines are for Normal memory. memset clears whole blocks of zeroes
// with DC ZVA, which generates an alignment fault on any type of Device
// memory (Arm ARM, DC ZVA). The one device memory the kernel reaches through
// these symbols is the firmware framebuffer, a PCI aperture: slice copies and
// fills, and the console and boot-graphics copies. Its address window is
// registered in breenix_kmem_aperture, and a range that touches the window
// (either range of a copy) is copied or set one byte at a time, the accesses
// the kernel made there before F2: no wider access and no DC ZVA reaches
// it. MMIO registers are read and written with volatile accessors and must
// not be passed to these routines.
//
// The includer defines these assembler macros:
//   KMEM_FUNC name     start a global function called name
//   KMEM_ALIAS name    a second global name at the same address, or nothing
//   KMEM_END name      close the function (ELF .size), or nothing
//   KMEM_B name        branch to the function called name
//   KMEM_LOAD_ZVA reg  load breenix_kmem_zva_bytes into reg: the DC ZVA block
//                      size in bytes, or 0 when DC ZVA must not be used
//   KMEM_LOAD_APERTURE lo, hi
//                      load breenix_kmem_aperture: the window [lo, hi) that
//                      keeps byte accesses, empty when both are 0
//
// Registers: x0-x2 are the arguments, x3 the destination cursor, x4-x14
// scratch. Nothing else is touched, and none of the routines uses the stack.

    .text

// memcpy(dst x0, src x1, n x2) -> x0. The ranges must not overlap, except that
// memmove uses this forward copy when dst <= src, so a load always precedes
// the stores that could overwrite its bytes.
    .p2align 6
KMEM_FUNC breenix_kmem_memcpy
KMEM_ALIAS memcpy
    mov     x3, x0
    cmp     x2, #8
    b.lo    19f
    // Either range touching the aperture [x9, x10): byte loop. Each test is
    // start < hi and start + n > lo; CCMP clears C when start >= hi.
    KMEM_LOAD_APERTURE x9, x10
    cmp     x3, x10
    add     x11, x3, x2
    ccmp    x11, x9, #0, lo
    b.hi    19f
    cmp     x1, x10
    add     x11, x1, x2
    ccmp    x11, x9, #0, lo
    b.hi    19f
    cmp     x2, #16
    b.lo    18f
    // Align the destination to 8 bytes (at most 7 byte copies).
    neg     x4, x3
    ands    x4, x4, #7
    b.eq    11f
    sub     x2, x2, x4
10: ldrb    w5, [x1], #1
    strb    w5, [x3], #1
    subs    x4, x4, #1
    b.ne    10b
11: // The destination is 8-byte aligned and at least 9 bytes remain.
    ands    x4, x1, #7
    b.ne    15f
    // Same alignment: 64 bytes per iteration.
    subs    x2, x2, #64
    b.lo    13f
12: ldp     x6, x7, [x1]
    ldp     x8, x9, [x1, #16]
    ldp     x10, x11, [x1, #32]
    ldp     x12, x13, [x1, #48]
    add     x1, x1, #64
    stp     x6, x7, [x3]
    stp     x8, x9, [x3, #16]
    stp     x10, x11, [x3, #32]
    stp     x12, x13, [x3, #48]
    add     x3, x3, #64
    subs    x2, x2, #64
    b.hs    12b
13: add     x2, x2, #64
    tbz     x2, #5, 14f
    ldp     x6, x7, [x1]
    ldp     x8, x9, [x1, #16]
    add     x1, x1, #32
    stp     x6, x7, [x3]
    stp     x8, x9, [x3, #16]
    add     x3, x3, #32
14: tbz     x2, #4, 140f
    ldp     x6, x7, [x1], #16
    stp     x6, x7, [x3], #16
140:
    tbz     x2, #3, 141f
    ldr     x6, [x1], #8
    str     x6, [x3], #8
141:
    and     x2, x2, #7
    b       19f
15: // Different alignment. x4 = src & 7 (1-7). Read aligned source words and
    // build each destination word as (lower >> 8*x4) | (upper << (64 - 8*x4)).
    lsl     x5, x4, #3
    neg     x6, x5
    bic     x1, x1, #7
    ldr     x7, [x1], #8
    subs    x2, x2, #32
    b.lo    17f
16: ldp     x8, x9, [x1]
    ldp     x10, x11, [x1, #16]
    add     x1, x1, #32
    lsr     x12, x7, x5
    lsl     x13, x8, x6
    orr     x12, x12, x13
    lsr     x13, x8, x5
    lsl     x14, x9, x6
    orr     x13, x13, x14
    stp     x12, x13, [x3]
    lsr     x12, x9, x5
    lsl     x14, x10, x6
    orr     x12, x12, x14
    lsr     x13, x10, x5
    lsl     x14, x11, x6
    orr     x13, x13, x14
    stp     x12, x13, [x3, #16]
    add     x3, x3, #32
    mov     x7, x11
    subs    x2, x2, #32
    b.hs    16b
17: add     x2, x2, #32
170:
    cmp     x2, #8
    b.lo    171f
    ldr     x8, [x1], #8
    lsr     x12, x7, x5
    lsl     x13, x8, x6
    orr     x12, x12, x13
    str     x12, [x3], #8
    mov     x7, x8
    sub     x2, x2, #8
    b       170b
171:
    // x7 is the word at x1 - 8; the next unread source byte is x4 into it.
    sub     x1, x1, #8
    add     x1, x1, x4
    b       19f
18: // Fewer than 16 bytes. One word first when both pointers allow it.
    orr     x4, x3, x1
    tst     x4, #7
    b.ne    19f
    tbz     x2, #3, 19f
    ldr     x6, [x1], #8
    str     x6, [x3], #8
    and     x2, x2, #7
19: cbz     x2, 191f
190:
    ldrb    w5, [x1], #1
    strb    w5, [x3], #1
    subs    x2, x2, #1
    b.ne    190b
191:
    ret
KMEM_END breenix_kmem_memcpy

// memmove(dst x0, src x1, n x2) -> x0. Copies forward through memcpy unless
// the destination starts inside the source, then copies backward from the
// end, again loading each chunk before storing it.
    .p2align 6
KMEM_FUNC breenix_kmem_memmove
KMEM_ALIAS memmove
    sub     x4, x0, x1
    cmp     x4, x2
    b.lo    30f
    KMEM_B  breenix_kmem_memcpy
30: // 0 <= dst - src < n.
    cbz     x4, 59f
    // The two ranges together are [src, dst + n). Touching the aperture
    // [x9, x10): byte loop.
    KMEM_LOAD_APERTURE x9, x10
    cmp     x1, x10
    add     x11, x0, x2
    ccmp    x11, x9, #0, lo
    cset    x12, hi
    add     x1, x1, x2
    add     x3, x0, x2
    cbnz    x12, 58f
    cmp     x2, #16
    b.lo    57f
    // Align the destination end down to 8 bytes.
    ands    x4, x3, #7
    b.eq    41f
    sub     x2, x2, x4
40: ldrb    w5, [x1, #-1]!
    strb    w5, [x3, #-1]!
    subs    x4, x4, #1
    b.ne    40b
41: ands    x4, x1, #7
    b.ne    45f
    subs    x2, x2, #64
    b.lo    43f
42: ldp     x6, x7, [x1, #-16]
    ldp     x8, x9, [x1, #-32]
    ldp     x10, x11, [x1, #-48]
    ldp     x12, x13, [x1, #-64]!
    stp     x6, x7, [x3, #-16]
    stp     x8, x9, [x3, #-32]
    stp     x10, x11, [x3, #-48]
    stp     x12, x13, [x3, #-64]!
    subs    x2, x2, #64
    b.hs    42b
43: add     x2, x2, #64
    tbz     x2, #5, 44f
    ldp     x6, x7, [x1, #-16]
    ldp     x8, x9, [x1, #-32]!
    stp     x6, x7, [x3, #-16]
    stp     x8, x9, [x3, #-32]!
44: tbz     x2, #4, 440f
    ldp     x6, x7, [x1, #-16]!
    stp     x6, x7, [x3, #-16]!
440:
    tbz     x2, #3, 441f
    ldr     x6, [x1, #-8]!
    str     x6, [x3, #-8]!
441:
    and     x2, x2, #7
    b       58f
45: // Different alignment, from the end. x1 & ~7 is the word holding the last
    // source byte; each destination word is (lower >> 8*x4) | (upper << (64 - 8*x4)).
    lsl     x5, x4, #3
    neg     x6, x5
    bic     x1, x1, #7
    ldr     x7, [x1]
    subs    x2, x2, #32
    b.lo    47f
46: ldp     x10, x11, [x1, #-16]
    ldp     x8, x9, [x1, #-32]!
    lsr     x12, x11, x5
    lsl     x13, x7, x6
    orr     x13, x12, x13
    lsr     x12, x10, x5
    lsl     x14, x11, x6
    orr     x12, x12, x14
    stp     x12, x13, [x3, #-16]
    lsr     x12, x9, x5
    lsl     x14, x10, x6
    orr     x13, x12, x14
    lsr     x12, x8, x5
    lsl     x14, x9, x6
    orr     x12, x12, x14
    stp     x12, x13, [x3, #-32]!
    mov     x7, x8
    subs    x2, x2, #32
    b.hs    46b
47: add     x2, x2, #32
470:
    cmp     x2, #8
    b.lo    471f
    ldr     x8, [x1, #-8]!
    lsr     x12, x8, x5
    lsl     x13, x7, x6
    orr     x12, x12, x13
    str     x12, [x3, #-8]!
    mov     x7, x8
    sub     x2, x2, #8
    b       470b
471:
    // x7 is the word at x1; the unread source ends x4 bytes into it.
    add     x1, x1, x4
    b       58f
57: // Fewer than 16 bytes. One word first when both ends allow it.
    orr     x4, x3, x1
    tst     x4, #7
    b.ne    58f
    tbz     x2, #3, 58f
    ldr     x6, [x1, #-8]!
    str     x6, [x3, #-8]!
    and     x2, x2, #7
58: cbz     x2, 59f
580:
    ldrb    w5, [x1, #-1]!
    strb    w5, [x3, #-1]!
    subs    x2, x2, #1
    b.ne    580b
59: ret
KMEM_END breenix_kmem_memmove

// memset(dst x0, c w1, n x2) -> x0. Sets n bytes to the low byte of c.
    .p2align 6
KMEM_FUNC breenix_kmem_memset
KMEM_ALIAS memset
    KMEM_LOAD_ZVA x3
    KMEM_B  breenix_kmem_memset_zva
KMEM_END breenix_kmem_memset

// memset_zva(dst x0, c w1, n x2, zva x3) -> x0: memset with the DC ZVA block
// size as the fourth argument (0 = do not use DC ZVA). A nonzero size must be
// the block size DCZID_EL0 reports, a power of two from 16 to 2048, and
// DCZID_EL0.DZP must be clear; the kernel checks both before it sets the word.
    .p2align 6
KMEM_FUNC breenix_kmem_memset_zva
    mov     x4, x3
    mov     x3, x0
    and     x1, x1, #0xff
    mov     x5, #0x0101010101010101
    mul     x5, x5, x1
    cmp     x2, #8
    b.lo    89f
    // Touching the aperture [x9, x10): byte stores, never DC ZVA.
    KMEM_LOAD_APERTURE x9, x10
    cmp     x3, x10
    add     x11, x3, x2
    ccmp    x11, x9, #0, lo
    b.hi    89f
    cmp     x2, #16
    b.lo    88f
    // Align the destination to 8 bytes (at most 7 byte stores).
    neg     x6, x3
    ands    x6, x6, #7
    b.eq    71f
    sub     x2, x2, x6
70: strb    w5, [x3], #1
    subs    x6, x6, #1
    b.ne    70b
71: // Zero, DC ZVA allowed and at least two blocks: store up to the next block
    // boundary, zero whole blocks, and leave the rest to the stores below.
    cbnz    x5, 75f
    cbz     x4, 75f
    cmp     x2, x4, lsl #1
    b.lo    75f
    sub     x6, x4, #1
    neg     x7, x3
    and     x7, x7, x6
    sub     x2, x2, x7
    cbz     x7, 73f
72: str     xzr, [x3], #8
    subs    x7, x7, #8
    b.ne    72b
73: dc      zva, x3
    add     x3, x3, x4
    sub     x2, x2, x4
    cmp     x2, x4
    b.hs    73b
75: subs    x2, x2, #64
    b.lo    77f
76: stp     x5, x5, [x3]
    stp     x5, x5, [x3, #16]
    stp     x5, x5, [x3, #32]
    stp     x5, x5, [x3, #48]
    add     x3, x3, #64
    subs    x2, x2, #64
    b.hs    76b
77: add     x2, x2, #64
    tbz     x2, #5, 78f
    stp     x5, x5, [x3]
    stp     x5, x5, [x3, #16]
    add     x3, x3, #32
78: tbz     x2, #4, 79f
    stp     x5, x5, [x3], #16
79: tbz     x2, #3, 80f
    str     x5, [x3], #8
80: and     x2, x2, #7
    b       89f
88: // Fewer than 16 bytes. One word first when the destination allows it.
    tst     x3, #7
    b.ne    89f
    tbz     x2, #3, 89f
    str     x5, [x3], #8
    and     x2, x2, #7
89: cbz     x2, 99f
90: strb    w5, [x3], #1
    subs    x2, x2, #1
    b.ne    90b
99: ret
KMEM_END breenix_kmem_memset_zva
