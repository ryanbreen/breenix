//! Gap plan F5 (M5): BreenFS's CRC-32C routines compute one function.
//!
//! The slicing-by-8 table and the CPU's CRC-32C instruction must agree with
//! a bit-at-a-time reference for lengths 0 to 4096 at 16 offsets, and
//! `checksum` must run the routine `crc32c.rs` documents for this build.
//! The 5 cases run on a CPU with or without the instruction; without it, the hardware
//! case checks that `checksum` runs the table instead.
use breenfs_host_tests::crc32c::{
    checksum, for_each_block, hardware_available, routine, update_hardware, update_table, Crc32c,
    Routine,
};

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
// Twice the widest word the routines read, so each offset mod 8 is reached.
const ALIGNMENTS: usize = 16;

/// Whether this CPU implements the instruction, asked of the host OS.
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

/// The routine `crc32c::hardware_available` selects in this build. x86-64
/// reads CPUID. ARM64 outside the Breenix kernel runs at EL0, so it follows
/// the compilation target's `crc` feature and not the CPU: a generic
/// aarch64 Linux build selects the table even on a CPU with the instruction.
fn dispatch_selects_hardware() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        cfg!(target_feature = "crc")
    }
    #[cfg(target_arch = "x86_64")]
    {
        hardware_present()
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

#[test]
fn data_block_checksums_keep_block_order_at_both_alignments() {
    fn check<const SIZE: usize>() {
        let bytes = random_bytes(0x24e6_1c32, 7 * SIZE + 8);
        let aligned = bytes.as_ptr().align_offset(core::mem::align_of::<u64>());
        for offset in [aligned, aligned + 1] {
            let (blocks, _) = bytes[offset..][..7 * SIZE].as_chunks::<SIZE>();
            let mut checksums = Vec::new();
            for_each_block(blocks, |crc| {
                checksums.push(crc);
                Ok::<_, ()>(())
            }).unwrap();
            let expected: Vec<_> = blocks.iter().map(|block| !update_bytewise(!0, block)).collect();
            assert_eq!(checksums, expected, "size {SIZE}, offset {offset}");
        }
    }

    check::<BLOCK>();
    check::<24>();
}

/// Each routine against `update_bytewise` at each length 0..=4096 and
/// each of 16 offsets, from a nonzero running value as mid-stream.
fn agrees_everywhere(name: &str, routine: impl Fn(u32, &[u8]) -> u32) {
    let buffer = random_bytes(0x5eed_f5c3, BLOCK + ALIGNMENTS);
    for align in 0..ALIGNMENTS {
        for len in 0..=BLOCK {
            let bytes = &buffer[align..align + len];
            let start = 0x1234_5678 ^ len as u32;
            assert_eq!(routine(start, bytes), update_bytewise(start, bytes), "{name}, align {align}, len {len}");
        }
    }
}

/// RFC 3720 appendix B.4's vectors: the reference, then each routine under test.
#[test]
fn every_routine_matches_the_rfc3720_vectors() {
    let vectors: [(Vec<u8>, u32); 5] = [
        (b"123456789".to_vec(), 0xe306_9283),
        (vec![0; 32], 0x8a91_36aa),
        (vec![0xff; 32], 0x62a8_ab43),
        ((0..32).collect(), 0x46dd_794e),
        ((0..32).rev().collect(), 0x113f_db5c),
    ];
    for (bytes, want) in &vectors {
        assert_eq!(update_bytewise(!0, bytes) ^ !0, *want, "reference");
        assert_eq!(update_table(!0, bytes) ^ !0, *want, "table");
        assert_eq!(checksum(bytes), *want, "checksum");
        let mut crc = Crc32c::new();
        let (head, tail) = bytes.split_at(bytes.len() / 3);
        crc.update(head);
        crc.update(tail);
        assert_eq!(crc.finish(), *want, "Crc32c in two pieces");
        if hardware_present() {
            // SAFETY: the host reports the instruction.
            assert_eq!(unsafe { update_hardware(!0, bytes) } ^ !0, *want, "hardware");
        }
    }
}

#[test]
fn table_agrees_with_the_reference_at_every_length_and_alignment() {
    agrees_everywhere("table", update_table);
}

/// On a CPU with the instruction, the hardware routine against the
/// reference. On one without it the instruction cannot run, and BreenFS's
/// supported path there is the table, which `table_agrees_...` checks: this
/// case then checks that the table is the routine `checksum` runs.
#[test]
fn hardware_agrees_with_the_reference_where_the_cpu_has_it() {
    if !hardware_present() {
        assert!(
            std::ptr::fn_addr_eq(routine(), update_table as Routine),
            "this CPU has no CRC-32C instruction, but checksum does not run the table"
        );
        return;
    }
    // SAFETY: hardware_present() reported the instruction.
    agrees_everywhere("hardware", |crc, bytes| unsafe { update_hardware(crc, bytes) });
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
    }
}

/// The routine `checksum` and `Crc32c` run is the one `crc32c.rs` documents
/// for this build. Both routines return the same values, so the values
/// cannot show which ran; `crc32c::routine` is the only way the public path
/// reaches a routine, and this compares its choice. A public path that ran
/// the table where the build selects the instruction fails here, as does
/// the reverse.
#[test]
fn checksum_runs_the_builds_routine() {
    let hardware = dispatch_selects_hardware();
    assert_eq!(hardware_available(), hardware, "the dispatch read the CPU differently from crc32c.rs's rule");
    let (want, name): (Routine, &str) =
        if hardware { (update_hardware, "update_hardware") } else { (update_table, "update_table") };
    assert!(std::ptr::fn_addr_eq(routine(), want), "checksum and Crc32c do not run {name} in this build");
    let bytes = random_bytes(0xd15b, 3 * BLOCK + 5);
    assert_eq!(checksum(&bytes), update_bytewise(!0, &bytes) ^ !0);
}
