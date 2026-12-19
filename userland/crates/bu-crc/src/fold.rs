//! CRC-32 and CRC-64/XZ by carry-less multiplication. Tables reduce the
//! folded word.
use super::{crc32_tables, crc64_tables, IEEE_POLY, XZ_POLY};
use bu_sys::cpu::fold;

pub fn crc32(state: u32, bytes: &[u8]) -> Option<u32> {
    let (word, rest) = fold::<{ IEEE_POLY as u64 }>(u64::from(state), bytes)?;
    Some(crc32_tables(crc32_tables(0, &word), rest))
}

pub fn crc64(state: u64, bytes: &[u8]) -> Option<u64> {
    let (word, rest) = fold::<XZ_POLY>(state, bytes)?;
    Some(crc64_tables(crc64_tables(0, &word), rest))
}

#[test]
fn folds_match_the_tables() {
    let data: std::vec::Vec<u8> = (0..1000u32)
        .map(|i| (i.wrapping_mul(0x9e37_79b1) >> 24) as u8)
        .collect();
    let mut folded = 0;
    for start in 0..17 {
        for end in start..data.len() {
            let bytes = &data[start..end];
            for state in [0, !0, 0x0123_4567_89ab_cdef] {
                if let Some(sum) = crc64(state, bytes) {
                    assert_eq!(sum, crc64_tables(state, bytes), "{start}..{end}");
                    let seed = state as u32;
                    assert_eq!(
                        crc32(seed, bytes),
                        Some(crc32_tables(seed, bytes)),
                        "{start}..{end}"
                    );
                    folded += 1;
                }
            }
        }
    }
    // Both build hosts have the instruction.
    assert!(folded > 0);
}
