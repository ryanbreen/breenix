//! The kernel's `memcpy`, `memmove` and `memset` on ARM64 (gap plan F2, §4 M1).
//!
//! Before F2 the kernel linked the `rlibc` crate's `memcpy`, `memmove` and
//! `memset`, which move one byte per iteration (two for `memset`). The
//! `compiler-builtins-mem` copies, built for `aarch64-breenix-kernel.json`
//! (`+strict-align,-neon`), are byte loops as well, but they are weak, so the
//! strong definitions here are the ones linked. The routines move 8-byte
//! words and 16-byte pairs with each access aligned to its size, and clear
//! whole blocks with `DC ZVA` when DCZID_EL0 allows it (`mem_routines.S`).
//! They are for Normal memory. The firmware framebuffer, which the console
//! and the boot graphics reach through these symbols, is registered with
//! `register_aperture`, and ranges that touch it keep byte accesses.
//! `tools/kmem-host-tests/tests/mem_routines.rs` runs the same assembly on an
//! AArch64 host against a byte reference.
//!
//! x86-64 is not affected: its compiler-builtins routines already use
//! `rep movsq` and `rep stosq`.

use core::sync::atomic::{AtomicU64, Ordering};

core::arch::global_asm!(concat!(
    r#"
    .macro KMEM_FUNC name
    .globl \name
    .type \name, %function
    .p2align 4
\name:
    .endm
    .macro KMEM_ALIAS name
    .globl \name
    .type \name, %function
\name:
    .endm
    .macro KMEM_END name
    .size \name, . - \name
    .endm
    .macro KMEM_B name
    b \name
    .endm
    .macro KMEM_LOAD_ZVA reg
    adrp \reg, breenix_kmem_zva_bytes
    ldr \reg, [\reg, :lo12:breenix_kmem_zva_bytes]
    .endm
    .macro KMEM_LOAD_APERTURE lo, hi
    adrp \lo, breenix_kmem_aperture
    add \lo, \lo, :lo12:breenix_kmem_aperture
    ldr \hi, [\lo, #8]
    ldr \lo, [\lo]
    .endm
"#,
    include_str!("mem_routines.S"),
    r#"
// The loops the kernel used before F2, kept only so the boot self-measurement
// can time them beside the new routines: one byte per iteration for the copy,
// two for the fill.
    .p2align 4
    .globl breenix_kmem_ref_copy_bytes
breenix_kmem_ref_copy_bytes:
    cbz     x2, 2f
1:  ldrb    w9, [x1], #1
    subs    x2, x2, #1
    strb    w9, [x0], #1
    b.ne    1b
2:  ret
    .p2align 4
    .globl breenix_kmem_ref_set_bytes
breenix_kmem_ref_set_bytes:
    lsr     x3, x2, #1
    cbz     x3, 2f
1:  strb    w1, [x0], #1
    strb    w1, [x0], #1
    subs    x3, x3, #1
    b.ne    1b
2:  tbz     x2, #0, 3f
    strb    w1, [x0]
3:  ret
"#
));

/// The `DC ZVA` block size `memset` uses, in bytes. It is 0, so `memset`
/// does not use `DC ZVA`, until `init` reads DCZID_EL0, and stays 0 when
/// DCZID_EL0 prohibits it. `DC ZVA` needs Normal memory and the MMU on.
#[no_mangle]
#[used]
#[allow(non_upper_case_globals)]
static breenix_kmem_zva_bytes: AtomicU64 = AtomicU64::new(0);

/// The firmware framebuffer's kernel address window `[lo, hi)`, or empty
/// (both 0). A `memcpy`, `memmove` or `memset` range that touches it is
/// copied or set one byte at a time (`mem_routines.S`).
#[no_mangle]
#[used]
#[allow(non_upper_case_globals)]
static breenix_kmem_aperture: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Register the firmware framebuffer, a PCI aperture, before the kernel
/// first draws to it. From then on the routines reach it only with the byte
/// accesses the kernel used there before F2: no wider loads or stores, and no
/// `DC ZVA`, which faults on Device memory (Arm ARM, DC ZVA). Parallels maps
/// GOP BAR0's first 16 MiB Normal Non-cacheable and the rest of the PCI
/// window Device (`parallels-loader/src/page_tables.rs`).
pub fn register_aperture(base: usize, len: usize) {
    // `lo` first: until `hi` is stored the window `[base, 0)` is empty.
    breenix_kmem_aperture[0].store(base as u64, Ordering::Release);
    breenix_kmem_aperture[1].store(base.saturating_add(len) as u64, Ordering::Release);
}

extern "C" {
    fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8;
    fn memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8;
    fn memset(dst: *mut u8, c: i32, n: usize) -> *mut u8;
    fn breenix_kmem_memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8;
    fn breenix_kmem_memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8;
    fn breenix_kmem_memset(dst: *mut u8, c: i32, n: usize) -> *mut u8;
    fn breenix_kmem_ref_copy_bytes(dst: *mut u8, src: *const u8, n: usize);
    fn breenix_kmem_ref_set_bytes(dst: *mut u8, c: i32, n: usize);
}

/// The usable `DC ZVA` block size for a DCZID_EL0 value (Arm ARM: bit 4 is
/// DZP, which prohibits `DC ZVA`; bits 3:0 are log2 of the block size in
/// 4-byte words, at most 9). Sizes outside 16..=2048 bytes are not used.
fn zva_block_bytes(dczid: u64) -> u64 {
    if dczid & (1 << 4) != 0 {
        return 0;
    }
    let bytes = 4u64 << (dczid & 0xf);
    if (16..=2048).contains(&bytes) {
        bytes
    } else {
        0
    }
}

/// Read DCZID_EL0 once, on the boot CPU with the MMU on, and let `memset`
/// clear whole blocks with `DC ZVA` from then on.
pub fn init() {
    let dczid: u64;
    // SAFETY: reading an ID register has no side effects.
    unsafe {
        core::arch::asm!("mrs {}, dczid_el0", out(reg) dczid, options(nomem, nostack, preserves_flags));
    }
    breenix_kmem_zva_bytes.store(zva_block_bytes(dczid), Ordering::Relaxed);
}

/// Plan §7 T4: time a 1 MiB copy and a 4 KiB zeroing through the linked
/// `memcpy` and `memset`, and the byte loops they replaced, once at boot.
/// Each figure is the best of four rounds. Both results are checked.
pub fn self_measure() {
    const COPY: usize = 1 << 20;
    const PAGE: usize = 4096;
    const FILL_REPS: u64 = 64;
    const ROUNDS: usize = 4;

    let mut src = alloc::vec::Vec::<u8>::new();
    let mut dst = alloc::vec::Vec::<u8>::new();
    if src.try_reserve_exact(COPY).is_err() || dst.try_reserve_exact(COPY + PAGE).is_err() {
        crate::serial_println!("[boot] Kernel mem routines: self-measurement skipped (no 2 MiB of heap)");
        return;
    }
    src.extend((0..COPY).map(|i| (i as u8).wrapping_mul(31) ^ (i >> 9) as u8));
    dst.resize(COPY + PAGE, 0);
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();
    // SAFETY: the offset is below 4096 and dst holds COPY + PAGE bytes.
    let page = unsafe { dst_ptr.add(dst_ptr.align_offset(PAGE)) };

    let freq = crate::arch_impl::aarch64::timer::frequency_hz().max(1);
    let best_ns = |run: &mut dyn FnMut()| -> u64 {
        let mut best = u64::MAX;
        for _ in 0..ROUNDS {
            let start = crate::arch_impl::aarch64::timer::rdtsc_serialized();
            run();
            let end = crate::arch_impl::aarch64::timer::rdtsc_serialized();
            best = best.min(end.wrapping_sub(start));
        }
        (u128::from(best) * 1_000_000_000 / u128::from(freq)) as u64
    };

    // SAFETY (each closure below): src and dst are distinct live buffers of at
    // least COPY bytes, and dst holds PAGE bytes from `page` on.
    let copy_ref_ns = best_ns(&mut || unsafe { breenix_kmem_ref_copy_bytes(dst_ptr, src_ptr, COPY) });
    unsafe { breenix_kmem_ref_set_bytes(dst_ptr, 0xee, COPY) };
    let copy_ns = best_ns(&mut || unsafe {
        memcpy(dst_ptr, src_ptr, COPY);
    });
    let copied = dst[..COPY] == src[..];

    let zero_ref_ns = best_ns(&mut || {
        for _ in 0..FILL_REPS {
            unsafe { breenix_kmem_ref_set_bytes(page, 0, PAGE) };
        }
    }) / FILL_REPS;
    unsafe { breenix_kmem_ref_set_bytes(page, 0x5a, PAGE) };
    let zero_ns = best_ns(&mut || {
        for _ in 0..FILL_REPS {
            unsafe { memset(page, 0, PAGE) };
        }
    }) / FILL_REPS;
    // SAFETY: `page` holds PAGE initialised bytes inside dst.
    let zeroed = unsafe { core::slice::from_raw_parts(page, PAGE) }.iter().all(|&b| b == 0);

    let linked = memcpy as usize == breenix_kmem_memcpy as usize
        && memmove as usize == breenix_kmem_memmove as usize
        && memset as usize == breenix_kmem_memset as usize;
    let rate = |bytes: usize, ns: u64| bytes as u64 * 1000 / ns.max(1);
    crate::serial_println!(
        "[boot] Kernel mem routines: linked={} dc_zva={}B; copy 1 MiB {} ns ({} MB/s), byte loop {} ns ({} MB/s); zero 4 KiB {} ns ({} MB/s), byte loop {} ns ({} MB/s); results {}",
        if linked { "yes" } else { "NO" },
        breenix_kmem_zva_bytes.load(Ordering::Relaxed),
        copy_ns, rate(COPY, copy_ns), copy_ref_ns, rate(COPY, copy_ref_ns),
        zero_ns, rate(PAGE, zero_ns), zero_ref_ns, rate(PAGE, zero_ref_ns),
        if copied && zeroed { "verified" } else { "WRONG" },
    );
}
