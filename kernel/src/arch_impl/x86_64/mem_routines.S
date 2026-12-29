// x86-64 memcpy, memmove, and memset for the kernel.
//
// Written from the Intel SDM (volume 2, MOVS and STOS) and the Intel
// optimization manual's chapter on string operations: a string instruction
// moves many bytes a cycle once it runs, and takes tens of cycles to start, so
// it is for long ranges only. Most of the kernel's copies are of 16 to 200
// bytes.
//
//   0 to 32 bytes     loads from both ends, which may overlap, then stores
//   33 to 256 bytes   blocks of 32 bytes, and the rest as above
//   more              one string instruction on aligned words of 8 bytes, and
//                     a word at each end, which may overlap it
//
// The kernel does not use vector registers, so these do not either.
//
// The includer defines these assembler macros:
//   KMEM_FUNC name     start a global function called name
//   KMEM_ALIAS name    a second global name at the same address, or nothing
//   KMEM_END name      close the function (ELF .size), or nothing
//
// Registers: rdi, rsi, and rdx are the arguments, rax the result (rdi as it
// was given), and rcx and r8 to r11 scratch. The direction flag is clear on
// entry, as the ABI has it, and stays so. None of the routines uses the stack.

    .text

// memmove(dst rdi, src rsi, n rdx) -> rax. Every byte is loaded before a store
// could overwrite it. When dst lies within the source, that means from the end.
    .p2align 6
KMEM_FUNC breenix_kmem_memmove
KMEM_ALIAS memmove
    mov     rax, rdi
    cmp     rdx, 32
    jbe     30f
    mov     rcx, rdi
    sub     rcx, rsi
    cmp     rcx, rdx
    jae     25f
    // Blocks of 32 bytes from the end, until 32 or fewer are left at the start.
20: mov     r8, [rsi + rdx - 8]
    mov     r9, [rsi + rdx - 16]
    mov     r10, [rsi + rdx - 24]
    mov     r11, [rsi + rdx - 32]
    mov     [rdi + rdx - 8], r8
    mov     [rdi + rdx - 16], r9
    mov     [rdi + rdx - 24], r10
    mov     [rdi + rdx - 32], r11
    sub     rdx, 32
    cmp     rdx, 32
    ja      20b
    jmp     30f
KMEM_END breenix_kmem_memmove

// memcpy(dst rdi, src rsi, n rdx) -> rax. memmove goes on here when dst lies
// before the source or beyond its end, so this too loads a byte before a store
// from a lower address could overwrite it.
    .p2align 6
KMEM_FUNC breenix_kmem_memcpy
KMEM_ALIAS memcpy
    mov     rax, rdi
    cmp     rdx, 32
    jbe     30f
25: cmp     rdx, 256
    ja      40f
26: mov     r8, [rsi]
    mov     r9, [rsi + 8]
    mov     r10, [rsi + 16]
    mov     r11, [rsi + 24]
    mov     [rdi], r8
    mov     [rdi + 8], r9
    mov     [rdi + 16], r10
    mov     [rdi + 24], r11
    add     rsi, 32
    add     rdi, 32
    sub     rdx, 32
    cmp     rdx, 32
    ja      26b

    // 32 bytes or fewer: all of them are loaded before the first store.
30: cmp     edx, 16
    jb      31f
    mov     r8, [rsi]
    mov     r9, [rsi + 8]
    mov     r10, [rsi + rdx - 16]
    mov     r11, [rsi + rdx - 8]
    mov     [rdi], r8
    mov     [rdi + 8], r9
    mov     [rdi + rdx - 16], r10
    mov     [rdi + rdx - 8], r11
    ret
31: cmp     edx, 8
    jb      32f
    mov     r8, [rsi]
    mov     r9, [rsi + rdx - 8]
    mov     [rdi], r8
    mov     [rdi + rdx - 8], r9
    ret
32: cmp     edx, 4
    jb      33f
    mov     r8d, [rsi]
    mov     r9d, [rsi + rdx - 4]
    mov     [rdi], r8d
    mov     [rdi + rdx - 4], r9d
    ret
    // 1 to 3 bytes: the first, the last, and the one at half the length.
33: test    edx, edx
    je      34f
    movzx   r8d, byte ptr [rsi]
    movzx   r9d, byte ptr [rsi + rdx - 1]
    mov     ecx, edx
    shr     ecx, 1
    movzx   r10d, byte ptr [rsi + rcx]
    mov     [rdi], r8b
    mov     [rdi + rcx], r10b
    mov     [rdi + rdx - 1], r9b
34: ret

    // The words at both ends are loaded first and stored last. Between them
    // the string instruction starts at an aligned destination.
40: mov     r8, [rsi]
    mov     r9, [rsi + rdx - 8]
    lea     r10, [rdi + rdx - 8]
    mov     ecx, edi
    neg     ecx
    and     ecx, 7
    add     rsi, rcx
    add     rdi, rcx
    sub     rdx, rcx
    mov     rcx, rdx
    shr     rcx, 3
    rep movsq
    mov     [rax], r8
    mov     [r10], r9
    ret
KMEM_END breenix_kmem_memcpy

// memset(dst rdi, value esi, n rdx) -> rax. Only the value's low byte counts.
    .p2align 6
KMEM_FUNC breenix_kmem_memset
KMEM_ALIAS memset
    movzx   esi, sil
    movabs  rcx, 0x0101010101010101
    imul    rsi, rcx
    mov     rax, rdi
    cmp     rdx, 32
    jbe     60f
    cmp     rdx, 256
    ja      70f
50: mov     [rdi], rsi
    mov     [rdi + 8], rsi
    mov     [rdi + 16], rsi
    mov     [rdi + 24], rsi
    add     rdi, 32
    sub     rdx, 32
    cmp     rdx, 32
    ja      50b
60: cmp     edx, 16
    jb      61f
    mov     [rdi], rsi
    mov     [rdi + 8], rsi
    mov     [rdi + rdx - 16], rsi
    mov     [rdi + rdx - 8], rsi
    ret
61: cmp     edx, 8
    jb      62f
    mov     [rdi], rsi
    mov     [rdi + rdx - 8], rsi
    ret
62: cmp     edx, 4
    jb      63f
    mov     [rdi], esi
    mov     [rdi + rdx - 4], esi
    ret
63: test    edx, edx
    je      64f
    mov     ecx, edx
    shr     ecx, 1
    mov     [rdi], sil
    mov     [rdi + rcx], sil
    mov     [rdi + rdx - 1], sil
64: ret
70: mov     r8, rdi
    mov     [rdi], rsi
    mov     [rdi + rdx - 8], rsi
    mov     ecx, edi
    neg     ecx
    and     ecx, 7
    add     rdi, rcx
    sub     rdx, rcx
    mov     rcx, rdx
    shr     rcx, 3
    mov     rax, rsi
    rep stosq
    mov     rax, r8
    ret
KMEM_END breenix_kmem_memset
