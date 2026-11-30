//! The ARM64 kernel's `memcpy`, `memmove` and `memset` (gap plan F2, §4 M1),
//! driven natively on an AArch64 host through the kernel's own
//! `mem_routines.S` and checked against a byte-at-a-time reference.
//!
//! Each case runs the 301 lengths 0..=300 at the 16 x 16 source and
//! destination alignments 0..15 and compares the whole buffer, guard bytes on
//! both sides included, with the reference. `memmove` runs each case in both
//! overlap directions. `memset` runs with `DC ZVA` off and with the host's own
//! block size from DCZID_EL0, so both of its zeroing paths are exercised.
//!
//! The routines are AArch64 assembly; on other hosts this file is empty.
#![cfg(target_arch = "aarch64")]

use std::alloc::{alloc, dealloc, Layout};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// Held by the tests that change a word the routines read, so a test running
/// in parallel does not see another test's setting.
static GLOBALS: Mutex<()> = Mutex::new(());

fn hold_globals() -> MutexGuard<'static, ()> {
    GLOBALS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The assembler macros the shared body needs, for this host's object format.
/// The host build defines only the `breenix_kmem_*` names: it must not replace
/// the host C library's own `memcpy`, `memmove` and `memset`.
#[cfg(target_vendor = "apple")]
macro_rules! host_prelude {
    () => {
        r#"
    .macro KMEM_FUNC name
    .globl _\name
    .p2align 4
_\name:
    .endm
    .macro KMEM_ALIAS name
    .endm
    .macro KMEM_END name
    .endm
    .macro KMEM_B name
    b _\name
    .endm
    .macro KMEM_LOAD_ZVA reg
    adrp \reg, _breenix_kmem_zva_bytes@PAGE
    ldr \reg, [\reg, _breenix_kmem_zva_bytes@PAGEOFF]
    .endm
    .macro KMEM_LOAD_APERTURE lo, hi
    adrp \lo, _breenix_kmem_aperture@PAGE
    add \lo, \lo, _breenix_kmem_aperture@PAGEOFF
    ldr \hi, [\lo, #8]
    ldr \lo, [\lo]
    .endm
"#
    };
}

#[cfg(not(target_vendor = "apple"))]
macro_rules! host_prelude {
    () => {
        r#"
    .macro KMEM_FUNC name
    .globl \name
    .type \name, %function
    .p2align 4
\name:
    .endm
    .macro KMEM_ALIAS name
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
"#
    };
}

std::arch::global_asm!(concat!(
    host_prelude!(),
    include_str!("../../../kernel/src/arch_impl/aarch64/mem_routines.S")
));

/// The `DC ZVA` block size the public `memset` entry reads (0 = do not use
/// `DC ZVA`). Only `public_memset_reads_the_block_size` calls that entry.
#[no_mangle]
#[allow(non_upper_case_globals)]
static breenix_kmem_zva_bytes: AtomicU64 = AtomicU64::new(0);

/// The address window `[lo, hi)` the routines treat as the firmware
/// framebuffer (empty when both are 0). Only
/// `framebuffer_aperture_keeps_byte_accesses` sets it, over its own buffer.
#[no_mangle]
#[allow(non_upper_case_globals)]
static breenix_kmem_aperture: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

fn set_aperture(start: *mut u8, len: usize) {
    breenix_kmem_aperture[0].store(start as u64, Ordering::SeqCst);
    breenix_kmem_aperture[1].store(start as u64 + len as u64, Ordering::SeqCst);
}

extern "C" {
    fn breenix_kmem_memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8;
    fn breenix_kmem_memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8;
    fn breenix_kmem_memset(dst: *mut u8, c: i32, n: usize) -> *mut u8;
    fn breenix_kmem_memset_zva(dst: *mut u8, c: i32, n: usize, zva_bytes: u64) -> *mut u8;
}

const MAX_LEN: usize = 300;
const ALIGNS: usize = 16;
/// Guard bytes on each side of the region the routines may touch.
const GUARD: usize = 64;

/// A 4 KiB-aligned heap buffer, so `base + offset` has a known alignment.
struct Buffer {
    ptr: *mut u8,
    layout: Layout,
}

impl Buffer {
    fn new(len: usize) -> Self {
        let layout = Layout::from_size_align(len, 4096).unwrap();
        // SAFETY: the layout's size is above 0.
        let ptr = unsafe { alloc(layout) };
        assert!(!ptr.is_null());
        Buffer { ptr, layout }
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` owns `layout.size()` bytes for the buffer's lifetime.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
    }

    fn at(&self, offset: usize) -> *mut u8 {
        assert!(offset <= self.layout.size());
        // SAFETY: in bounds, checked above.
        unsafe { self.ptr.add(offset) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with this layout.
        unsafe { dealloc(self.ptr, self.layout) };
    }
}

/// A pseudo-random byte pattern (xorshift), so a byte taken from the wrong
/// offset is unlikely to match the expected one.
fn fill_pattern(bytes: &mut [u8], seed: u32) {
    let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    for byte in bytes {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *byte = (state >> 24) as u8;
    }
}

fn first_difference(actual: &[u8], expected: &[u8]) -> Option<usize> {
    actual.iter().zip(expected).position(|(a, e)| a != e)
}

#[test]
fn memcpy_matches_bytes_at_every_length_and_alignment() {
    let span = GUARD + ALIGNS + MAX_LEN + GUARD;
    let mut src = Buffer::new(span);
    let mut dst = Buffer::new(span);
    fill_pattern(src.bytes(), 1);
    for len in 0..=MAX_LEN {
        for src_align in 0..ALIGNS {
            for dst_align in 0..ALIGNS {
                fill_pattern(dst.bytes(), (len * 256 + src_align * 16 + dst_align) as u32 + 7);
                let mut expected = dst.bytes().to_vec();
                let from = GUARD + src_align;
                let to = GUARD + dst_align;
                expected[to..to + len].copy_from_slice(&src.bytes()[from..from + len]);
                // SAFETY: both ranges lie inside their buffers and do not overlap.
                let returned = unsafe { breenix_kmem_memcpy(dst.at(to), src.at(from), len) };
                assert_eq!(returned, dst.at(to), "memcpy return value, len {len}");
                if let Some(at) = first_difference(dst.bytes(), &expected) {
                    panic!(
                        "memcpy len {len} src_align {src_align} dst_align {dst_align}: \
                         byte {at} (region starts at {to}) is {:#04x}, expected {:#04x}",
                        dst.bytes()[at], expected[at]
                    );
                }
            }
        }
    }
}

/// Distances `dst - src` for one case: the nearest overlapping distance with
/// the right alignment in each direction, and one near half the length.
fn overlapping_distances(len: usize, src_align: usize, dst_align: usize) -> Vec<isize> {
    let residue = ((dst_align + ALIGNS - src_align) % ALIGNS) as isize;
    let mut distances = Vec::new();
    for base in [residue, residue - ALIGNS as isize] {
        for step in [0isize, (len as isize / 2 / ALIGNS as isize) * ALIGNS as isize] {
            let distance = if base >= 0 { base + step } else { base - step };
            if distance != 0 && distance.unsigned_abs() < len && !distances.contains(&distance) {
                distances.push(distance);
            }
        }
    }
    distances
}

#[test]
fn memmove_matches_bytes_in_both_overlap_directions() {
    // A multiple of 16, so `from` has exactly `src_align`'s alignment.
    let reach = (MAX_LEN + ALIGNS).next_multiple_of(ALIGNS);
    let span = GUARD + reach + ALIGNS + MAX_LEN + reach + GUARD;
    let mut buffer = Buffer::new(span);
    let mut directions = [0usize; 2];
    for len in 0..=MAX_LEN {
        for src_align in 0..ALIGNS {
            for dst_align in 0..ALIGNS {
                for distance in overlapping_distances(len, src_align, dst_align) {
                    let from = GUARD + reach + src_align;
                    let to = (from as isize + distance) as usize;
                    assert_eq!(to % ALIGNS, dst_align);
                    fill_pattern(buffer.bytes(), (len * 4096 + from * 64 + to) as u32);
                    let mut expected = buffer.bytes().to_vec();
                    let moved = expected[from..from + len].to_vec();
                    expected[to..to + len].copy_from_slice(&moved);
                    // SAFETY: both ranges lie inside the buffer; memmove allows overlap.
                    let returned = unsafe { breenix_kmem_memmove(buffer.at(to), buffer.at(from), len) };
                    assert_eq!(returned, buffer.at(to), "memmove return value, len {len}");
                    if let Some(at) = first_difference(buffer.bytes(), &expected) {
                        panic!(
                            "memmove len {len} src {from} dst {to} (distance {distance}): \
                             byte {at} is {:#04x}, expected {:#04x}",
                            buffer.bytes()[at], expected[at]
                        );
                    }
                    directions[usize::from(distance > 0)] += 1;
                }
            }
        }
    }
    // Each direction ran.
    assert!(directions[0] > 0 && directions[1] > 0, "{directions:?}");
}

#[test]
fn memmove_without_overlap_and_onto_itself() {
    let span = 2 * (GUARD + ALIGNS + MAX_LEN) + GUARD;
    let mut buffer = Buffer::new(span);
    for len in 0..=MAX_LEN {
        for src_align in 0..ALIGNS {
            for dst_align in 0..ALIGNS {
                let low = GUARD + src_align;
                let high = (GUARD + ALIGNS + MAX_LEN + GUARD).next_multiple_of(ALIGNS) + dst_align;
                assert_eq!((low % ALIGNS, high % ALIGNS), (src_align, dst_align));
                for (from, to) in [(low, high), (high, low), (low, low)] {
                    fill_pattern(buffer.bytes(), (len * 4096 + from * 64 + to) as u32 + 3);
                    let mut expected = buffer.bytes().to_vec();
                    let moved = expected[from..from + len].to_vec();
                    expected[to..to + len].copy_from_slice(&moved);
                    // SAFETY: both ranges lie inside the buffer.
                    unsafe { breenix_kmem_memmove(buffer.at(to), buffer.at(from), len) };
                    assert_eq!(
                        first_difference(buffer.bytes(), &expected),
                        None,
                        "memmove len {len} src {from} dst {to}"
                    );
                }
            }
        }
    }
}

/// DCZID_EL0 (Arm ARM D23.2): bit 4 (DZP) prohibits `DC ZVA`; bits 3:0 are
/// log2 of the block size in 4-byte words.
fn host_zva_bytes() -> u64 {
    let dczid: u64;
    // SAFETY: DCZID_EL0 is readable at EL0.
    unsafe { std::arch::asm!("mrs {}, dczid_el0", out(reg) dczid, options(nomem, nostack)) };
    assert_eq!(dczid & (1 << 4), 0, "this host prohibits DC ZVA (DCZID_EL0 {dczid:#x}), so its path cannot be tested here");
    4 << (dczid & 0xf)
}

fn check_memset(len_limit: usize, values: &[u8], zva: u64, entry: &dyn Fn(*mut u8, i32, usize) -> *mut u8) {
    let span = GUARD + ALIGNS + len_limit + GUARD;
    let mut buffer = Buffer::new(span);
    for len in 0..=len_limit {
        for align in 0..ALIGNS {
            for &value in values {
                fill_pattern(buffer.bytes(), (len * 64 + align * 4) as u32 + u32::from(value));
                let mut expected = buffer.bytes().to_vec();
                let to = GUARD + align;
                expected[to..to + len].fill(value);
                // Pass the value with high bits set: memset uses only the low byte.
                let returned = entry(buffer.at(to), i32::from(value) | 0x7700, len);
                assert_eq!(returned, buffer.at(to), "memset return value, len {len}");
                if let Some(at) = first_difference(buffer.bytes(), &expected) {
                    panic!(
                        "memset len {len} align {align} value {value:#04x} zva {zva}: \
                         byte {at} (region starts at {to}) is {:#04x}, expected {:#04x}",
                        buffer.bytes()[at], expected[at]
                    );
                }
            }
        }
    }
}

#[test]
fn memset_matches_bytes_with_and_without_dc_zva() {
    let host_block = host_zva_bytes();
    for zva in [0, host_block] {
        let entry = |dst: *mut u8, c: i32, n: usize| {
            // SAFETY: check_memset passes a range inside its buffer.
            unsafe { breenix_kmem_memset_zva(dst, c, n, zva) }
        };
        check_memset(MAX_LEN, &[0x00, 0x5a, 0xff], zva, &entry);
    }
}

#[test]
fn memset_zeroes_many_blocks_at_every_alignment() {
    // Lengths around whole pages, so several blocks are zeroed by DC ZVA with
    // a stored head and tail on each side.
    let host_block = host_zva_bytes();
    let span = GUARD + 2 * 4096 + ALIGNS + GUARD;
    let mut buffer = Buffer::new(span);
    for len in [4096usize, 4096 + 1, 4096 - 1, 2 * 4096, 3 * host_block as usize + 24] {
        for align in 0..ALIGNS {
            fill_pattern(buffer.bytes(), (len + align) as u32);
            let mut expected = buffer.bytes().to_vec();
            let to = GUARD + align;
            expected[to..to + len].fill(0);
            // SAFETY: the range lies inside the buffer.
            unsafe { breenix_kmem_memset_zva(buffer.at(to), 0, len, host_block) };
            assert_eq!(first_difference(buffer.bytes(), &expected), None, "len {len} align {align}");
        }
    }
}

#[test]
fn public_memset_reads_the_block_size() {
    // The public entry takes its block size from breenix_kmem_zva_bytes, which
    // the kernel sets once at boot from DCZID_EL0 (0 until then).
    let _globals = hold_globals();
    let entry = |dst: *mut u8, c: i32, n: usize| {
        // SAFETY: check_memset passes a range inside its buffer.
        unsafe { breenix_kmem_memset(dst, c, n) }
    };
    for zva in [0, host_zva_bytes()] {
        breenix_kmem_zva_bytes.store(zva, Ordering::SeqCst);
        check_memset(MAX_LEN, &[0x00, 0xa5], zva, &entry);
    }
    breenix_kmem_zva_bytes.store(0, Ordering::SeqCst);
}

// The tests above pass for any correct copy or fill, including the byte loops
// the kernel linked before F2. The two below pass only for F2's paths: each
// fails on a routine that moves or stores one byte at a time.

/// The probe both copy checks use: `memcpy` from `GUARD` to `GUARD + 8`, 64
/// bytes, so the ranges overlap by 56 bytes. A routine that loads a byte and
/// stores it before loading the next repeats the first 8 source bytes across
/// the destination. F2's 64-byte loop loads the 64 bytes before it stores one,
/// so the destination receives the source as it was. Neither is a valid
/// `memcpy` use; the probe only shows which path ran.
const PROBE_LEN: usize = 64;
const PROBE_SHIFT: usize = 8;

/// The buffer before the probe, and after it for a block copy and for a byte
/// loop.
fn probe_expectations(buffer: &mut Buffer) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    fill_pattern(buffer.bytes(), 0x9e37);
    let before = buffer.bytes().to_vec();
    let (src, dst) = (GUARD, GUARD + PROBE_SHIFT);
    let mut block = before.clone();
    block[dst..dst + PROBE_LEN].copy_from_slice(&before[src..src + PROBE_LEN]);
    let mut bytewise = before.clone();
    for i in 0..PROBE_LEN {
        bytewise[dst + i] = bytewise[src + i];
    }
    assert_ne!(block, bytewise, "the probe must tell the two paths apart");
    (before, block, bytewise)
}

/// Run the probe on a buffer already holding `before`.
fn run_probe(buffer: &mut Buffer, before: &[u8]) -> Vec<u8> {
    buffer.bytes().copy_from_slice(before);
    // SAFETY: both ranges lie inside the buffer; the overlap is the probe.
    unsafe { breenix_kmem_memcpy(buffer.at(GUARD + PROBE_SHIFT), buffer.at(GUARD), PROBE_LEN) };
    buffer.bytes().to_vec()
}

#[test]
fn memcpy_moves_whole_blocks_not_bytes() {
    let mut buffer = Buffer::new(GUARD + PROBE_SHIFT + PROBE_LEN + GUARD);
    let (before, block, bytewise) = probe_expectations(&mut buffer);
    let after = run_probe(&mut buffer, &before);
    assert_ne!(after, bytewise, "memcpy moved one byte at a time");
    assert_eq!(after, block, "memcpy did not move the 64 bytes as one block");
}

#[test]
fn eligible_zero_fill_issues_dc_zva() {
    // Of the routines' instructions, DC ZVA alone writes outside the address
    // it is given: it clears the naturally aligned block that holds the
    // address (Arm ARM, DC ZVA). Tell the public entry the block is 16 bytes
    // on a host whose block is larger, and start the fill 16 bytes into a
    // host block. If the fill issues DC ZVA, the 16 bytes before the range
    // become 0x00; stores of any width leave them alone.
    let _globals = hold_globals();
    let block = host_zva_bytes() as usize;
    assert!(block > 16, "this host's DC ZVA block is {block} bytes; the witness needs more than 16");
    let mut buffer = Buffer::new(4 * block + GUARD);
    buffer.bytes().fill(0xaa);
    let start = block + 16;
    breenix_kmem_zva_bytes.store(16, Ordering::SeqCst);
    // SAFETY: the range lies inside the buffer, as do the host blocks it touches.
    unsafe { breenix_kmem_memset(buffer.at(start), 0, 2 * block) };
    breenix_kmem_zva_bytes.store(0, Ordering::SeqCst);
    let bytes = buffer.bytes();
    assert!(bytes[start..start + 2 * block].iter().all(|&b| b == 0), "the range was not zeroed");
    assert_eq!(&bytes[..block], &vec![0xaa; block][..], "a block below the range changed");
    assert!(
        bytes[block..start].iter().all(|&b| b == 0),
        "the eligible zero fill did not issue DC ZVA: the bytes before the range in its first block are {:02x?}",
        &bytes[block..start]
    );
}

#[test]
fn framebuffer_aperture_keeps_byte_accesses() {
    // A range that touches the registered framebuffer window is copied and
    // set one byte at a time, as before F2, so neither wide accesses nor
    // DC ZVA reach the device's aperture. The window here covers one byte
    // of a test buffer, which no other test uses.
    let _globals = hold_globals();

    // Copies: the block probe, with the window over one source byte that is
    // outside the destination, then over one destination byte that is
    // outside the source. Each must take the byte loop.
    let mut buffer = Buffer::new(GUARD + PROBE_SHIFT + PROBE_LEN + GUARD);
    let (before, _, bytewise) = probe_expectations(&mut buffer);
    for (side, at) in [("source", GUARD), ("destination", GUARD + PROBE_SHIFT + PROBE_LEN - 1)] {
        set_aperture(buffer.at(at), 1);
        let after = run_probe(&mut buffer, &before);
        set_aperture(std::ptr::null_mut(), 0);
        assert_eq!(after, bytewise, "a copy whose {side} touches the aperture did not move single bytes");
    }

    // A 0x00 fill of two host blocks, told the block is 16 bytes (the DC ZVA
    // witness in eligible_zero_fill_issues_dc_zva), with the window over the
    // range's last byte: only the range may change.
    let block = host_zva_bytes() as usize;
    assert!(block > 16, "this host's DC ZVA block is {block} bytes; the witness needs more than 16");
    let mut zeroed = Buffer::new(4 * block + GUARD);
    zeroed.bytes().fill(0xaa);
    let (start, len) = (block + 16, 2 * block);
    let mut expected = zeroed.bytes().to_vec();
    expected[start..start + len].fill(0);
    set_aperture(zeroed.at(start + len - 1), 1);
    // SAFETY: the range lies inside the buffer.
    unsafe { breenix_kmem_memset_zva(zeroed.at(start), 0, len, 16) };
    set_aperture(std::ptr::null_mut(), 0);
    if let Some(at) = first_difference(zeroed.bytes(), &expected) {
        panic!("a 0x00 fill touching the aperture changed byte {at} outside its range {start}..{}: DC ZVA ran", start + len);
    }

    // A backward move inside the window stays a correct memmove.
    let mut moved = Buffer::new(GUARD + MAX_LEN + ALIGNS + GUARD);
    for (from, to, len) in [(GUARD, GUARD + 13, 200usize), (GUARD + 3, GUARD + 8, 64), (GUARD, GUARD + 1, 15)] {
        fill_pattern(moved.bytes(), (from * 1000 + to + len) as u32);
        let mut expected = moved.bytes().to_vec();
        let source = expected[from..from + len].to_vec();
        expected[to..to + len].copy_from_slice(&source);
        set_aperture(moved.at(from), 1);
        // SAFETY: both ranges lie inside the buffer; memmove allows overlap.
        let returned = unsafe { breenix_kmem_memmove(moved.at(to), moved.at(from), len) };
        set_aperture(std::ptr::null_mut(), 0);
        assert_eq!(returned, moved.at(to));
        assert_eq!(first_difference(moved.bytes(), &expected), None, "memmove {from} -> {to}, {len} bytes, in the aperture");
    }
}
