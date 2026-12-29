//! The x86-64 kernel's `memcpy`, `memmove`, and `memset`, through the kernel's
//! own `mem_routines.S`, against a byte reference: every length to 300 and some
//! longer ones, at every alignment to 8, and for `memmove` at every distance at
//! which the ranges overlap in another way. The whole buffer is compared, so a
//! byte written beside the range counts too.
//!
//! The routines are x86-64 assembly; on other hosts this file is empty.
#![cfg(target_arch = "x86_64")]

#[cfg(target_vendor = "apple")]
macro_rules! host_prelude {
    () => {
        ".macro KMEM_FUNC name\n.globl _\\name\n_\\name:\n.endm\n.macro KMEM_ALIAS name\n.endm\n.macro KMEM_END name\n.endm\n"
    };
}
#[cfg(not(target_vendor = "apple"))]
macro_rules! host_prelude {
    () => {
        ".macro KMEM_FUNC name\n.globl \\name\n\\name:\n.endm\n.macro KMEM_ALIAS name\n.endm\n.macro KMEM_END name\n.endm\n"
    };
}

std::arch::global_asm!(concat!(host_prelude!(), include_str!("../../../kernel/src/arch_impl/x86_64/mem_routines.S")));

extern "C" {
    fn breenix_kmem_memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8;
    fn breenix_kmem_memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8;
    fn breenix_kmem_memset(dst: *mut u8, c: i32, n: usize) -> *mut u8;
}

/// Bytes on each side of a range that must keep their values.
const GUARD: usize = 40;

fn lengths() -> impl Iterator<Item = usize> {
    (0..=300).chain([511, 512, 513, 1000, 4095, 4096, 4097])
}

/// Bytes that differ from their neighbors at every distance used here.
fn pattern(length: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9u32;
    let bytes = (0..length).map(|_| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state >> 24) as u8
    });
    bytes.collect()
}

#[test]
fn a_copy_moves_its_range_and_nothing_else() {
    for n in lengths() {
        for (from, to) in (0..8).flat_map(|from| (0..8).map(move |to| (GUARD + from, GUARD + to))) {
            let source = pattern(n + 2 * GUARD);
            let mut actual = vec![0xa5; n + 2 * GUARD];
            let mut expected = actual.clone();
            expected[to..to + n].copy_from_slice(&source[from..from + n]);
            for copy in [breenix_kmem_memcpy, breenix_kmem_memmove] {
                actual.fill(0xa5);
                // SAFETY: both ranges lie in their buffers, with GUARD bytes to spare.
                let result = unsafe { copy(actual.as_mut_ptr().add(to), source.as_ptr().add(from), n) };
                assert_eq!(result, actual[to..].as_mut_ptr());
                assert!(actual == expected, "{n} bytes from {from} to {to}");
            }
        }
    }
}

#[test]
fn a_move_within_a_buffer_reads_each_byte_before_it_is_overwritten() {
    for n in lengths() {
        for distance in (0..=70).chain([n / 2, n.saturating_sub(1), n]) {
            for start in GUARD..GUARD + 8 {
                for (from, to) in [(start, start + distance), (start + distance, start)] {
                    let mut actual = pattern(n + distance + 2 * GUARD);
                    let mut expected = actual.clone();
                    expected.copy_within(from..from + n, to);
                    let base = actual.as_mut_ptr();
                    // SAFETY: both ranges lie in the buffer, with GUARD bytes to spare.
                    let result = unsafe { breenix_kmem_memmove(base.add(to), base.add(from), n) };
                    assert_eq!(result, actual[to..].as_mut_ptr());
                    assert!(actual == expected, "{n} bytes from {from} to {to}");
                }
            }
        }
    }
}

#[test]
fn a_fill_sets_its_range_to_the_low_byte_and_nothing_else() {
    for n in lengths() {
        for at in GUARD..GUARD + 8 {
            for value in [0, 0x5a, 0xff, 0x1234_56c3, -1] {
                let mut actual = pattern(n + 2 * GUARD);
                let mut expected = actual.clone();
                expected[at..at + n].fill(value as u8);
                // SAFETY: the range lies in the buffer, with GUARD bytes to spare.
                let result = unsafe { breenix_kmem_memset(actual.as_mut_ptr().add(at), value, n) };
                assert_eq!(result, actual[at..].as_mut_ptr());
                assert!(actual == expected, "{n} bytes at {at} to {value:#x}");
            }
        }
    }
}
