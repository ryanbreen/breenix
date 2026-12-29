//! The kernel's `memcpy`, `memmove`, and `memset` on x86-64.
//!
//! The copies that `compiler-builtins-mem` links start up to three string
//! instructions for each call, however short, and a kernel path makes many
//! short copies: they were a twelfth of an exec. Those copies are weak, so the
//! strong definitions here are the ones linked, as on ARM64.
//! `tools/kmem-host-tests/tests/mem_routines_x86.rs` runs the same assembly
//! against a byte reference.

core::arch::global_asm!(concat!(
    r#"
    .macro KMEM_FUNC name
    .globl \name
    .type \name, @function
\name:
    .endm
    .macro KMEM_ALIAS name
    .globl \name
    .type \name, @function
\name:
    .endm
    .macro KMEM_END name
    .size \name, . - \name
    .endm
"#,
    include_str!("mem_routines.S"),
));
