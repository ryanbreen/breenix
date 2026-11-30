//! Gap plan F5 (M5): BreenFS's CRC-32C routines compute one function.
//!
//! The slicing-by-8 table and the CPU's CRC-32C instruction must agree with
//! a bit-at-a-time reference for lengths 0 to 4096 at 16 offsets,
//! both when they only checksum and when they copy as they go.
use breenfs_host_tests::crc32c::{
    checksum, hardware_available, update_hardware, update_table, Crc32c,
};
use breenfs_host_tests::crc32c_copy::{checksum_copy, copy_hardware, copy_table};
use std::mem::MaybeUninit;

/// The reference, from the definition: shift each message bit through the
/// reflected register, XORing in the polynomial when a one falls out. It
/// shares no table or code with the routines under test.
fn update_bytewise(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0x82f6_3b78 } else { crc >> 1 };
        }
    }
    crc
}

const BLOCK: usize = 4096;
// Twice the widest word the routines read, so each offset mod 8 of one
// buffer, and of a source and destination pair, is reached.
const ALIGNMENTS: usize = 16;

fn hardware_present() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        std::arch::is_aarch64_feature_detected!("crc")
    }
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("sse4.2")
    }
}

/// Deterministic bytes (xorshift64*), so a failure names the same buffer each run.
fn random_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 56) as u8
        })
        .collect()
}

/// Run `copy` from `src` into a destination starting `offset` bytes into an
/// 8-aligned buffer, and return the CRC and the bytes it wrote.
fn copied(
    src: &[u8],
    offset: usize,
    copy: impl Fn(u32, &mut [MaybeUninit<u8>], &[u8]) -> u32,
) -> (u32, Vec<u8>) {
    let mut backing = vec![0u64; (offset + src.len()).div_ceil(8) + 1];
    let words = backing.len();
    // SAFETY: the u64 buffer is at least offset + len bytes long and outlives the view.
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(backing.as_mut_ptr().cast::<MaybeUninit<u8>>(), words * 8)
    };
    let crc = copy(!0, &mut bytes[offset..offset + src.len()], src);
    // SAFETY: the buffer was initialized as u64 zeros and the copy wrote bytes.
    let out = bytes[offset..offset + src.len()]
        .iter()
        .map(|b| unsafe { b.assume_init() })
        .collect();
    (crc, out)
}

#[test]
fn reference_matches_rfc3720_vectors() {
    let finish = |bytes: &[u8]| update_bytewise(!0, bytes) ^ !0;
    assert_eq!(finish(b"123456789"), 0xe306_9283);
    assert_eq!(finish(&[0; 32]), 0x8a91_36aa);
    assert_eq!(finish(&[0xff; 32]), 0x62a8_ab43);
    assert_eq!(finish(&(0..32).collect::<Vec<u8>>()), 0x46dd_794e);
    assert_eq!(finish(&(0..32).rev().collect::<Vec<u8>>()), 0x113f_db5c);
}

#[test]
fn table_and_hardware_agree_with_the_reference_at_every_length_and_alignment() {
    assert!(
        hardware_present(),
        "this host reports no CRC-32C instruction, so the hardware routine would go unchecked"
    );
    let buffer = random_bytes(0x5eed_f5c3, BLOCK + ALIGNMENTS);
    for align in 0..ALIGNMENTS {
        for len in 0..=BLOCK {
            let bytes = &buffer[align..align + len];
            // A nonzero running value, as in the middle of a stream.
            let start = 0x1234_5678 ^ len as u32;
            let expected = update_bytewise(start, bytes);
            assert_eq!(update_table(start, bytes), expected, "table, align {align}, len {len}");
            // SAFETY: hardware_present() reported the instruction.
            let hardware = unsafe { update_hardware(start, bytes) };
            assert_eq!(hardware, expected, "hardware, align {align}, len {len}");
        }
    }
}

#[test]
fn copying_routines_write_the_source_and_return_its_crc() {
    assert!(hardware_present(), "no CRC-32C instruction on this host");
    let buffer = random_bytes(0xc0b1_f5c3, BLOCK + ALIGNMENTS);
    for src_align in 0..ALIGNMENTS {
        // The destination at the same and at a different alignment mod 8.
        for dst_align in [src_align, (src_align + 3) % ALIGNMENTS] {
            for len in 0..=BLOCK {
                let src = &buffer[src_align..src_align + len];
                let expected = update_bytewise(!0, src);
                let (crc, out) = copied(src, dst_align, |c, d, s| copy_table(c, d, s));
                assert_eq!((crc, out.as_slice()), (expected, src), "table copy {src_align}/{dst_align}/{len}");
                // SAFETY: hardware_present() reported the instruction.
                let (crc, out) = copied(src, dst_align, |c, d, s| unsafe { copy_hardware(c, d, s) });
                assert_eq!((crc, out.as_slice()), (expected, src), "hardware copy {src_align}/{dst_align}/{len}");
            }
        }
    }
}

#[test]
fn random_buffers_agree_streamed_in_random_pieces() {
    for seed in 1..=64u64 {
        let len = (random_bytes(seed, 2).iter().fold(0usize, |n, &b| n * 256 + b as usize)) % (4 * BLOCK);
        let bytes = random_bytes(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15), len);
        let expected = update_bytewise(!0, &bytes) ^ !0;
        assert_eq!(checksum(&bytes), expected, "seed {seed}");
        let mut crc = Crc32c::new();
        let mut rest = bytes.as_slice();
        for cut in random_bytes(seed ^ 0xff, 8) {
            let (piece, tail) = rest.split_at((cut as usize * 37).min(rest.len()));
            crc.update(piece);
            rest = tail;
        }
        crc.update(rest);
        assert_eq!(crc.finish(), expected, "streamed, seed {seed}");
        let mut out = Vec::with_capacity(len);
        let crc = checksum_copy(&mut out.spare_capacity_mut()[..len], &bytes);
        // SAFETY: checksum_copy initialized the first len bytes.
        unsafe { out.set_len(len) };
        assert_eq!((crc, out.as_slice()), (expected, bytes.as_slice()), "copy, seed {seed}");
    }
}

#[test]
fn dispatch_finds_the_hosts_instruction() {
    assert!(hardware_present(), "no CRC-32C instruction on this host");
    assert!(hardware_available(), "the dispatch did not find the host's CRC-32C instruction");
    let bytes = random_bytes(0xd15b, 3 * BLOCK + 5);
    let expected = update_bytewise(!0, &bytes) ^ !0;
    assert_eq!(checksum(&bytes), expected);
    let mut out = Vec::with_capacity(bytes.len());
    let crc = checksum_copy(&mut out.spare_capacity_mut()[..bytes.len()], &bytes);
    // SAFETY: checksum_copy initialized the first len bytes.
    unsafe { out.set_len(bytes.len()) };
    assert_eq!((crc, out), (expected, bytes));
}
