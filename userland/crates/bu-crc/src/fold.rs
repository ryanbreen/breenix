//! CRC-32 and CRC-64/XZ by carry-less multiplication, after Gopal et al., "Fast CRC
//! Computation for Generic Polynomials Using PCLMULQDQ Instruction"
//! (Intel, 2009), sections "Folding" and "Bit Reflection". The constants
//! are computed here from the polynomial. Tables reduce the final word.
use super::{crc32_tables, crc64_tables, IEEE_POLY, XZ_POLY};

const STRIDE: usize = 64;
/// Shorter inputs go to the tables.
const LEAST: usize = 2 * STRIDE;

// x^n modulo the polynomial, bit-reflected. The product of two reflected
// words is one place short of 128 bits, so folding a 16-byte word over d
// bits takes x^(d + 63) for its first half and x^(d - 1) for its second.
// For CRC-32 the reflected polynomial occupies the low 32 bits. The
// first 32 shifts move the seed to bit 31, giving the corresponding
// powers x^(d + 31) and x^(d - 33) for the narrower remainder.
const fn power(poly: u64, n: usize) -> u64 {
    let mut r = 1 << 63;
    let mut i = 0;
    while i < n {
        r = (r >> 1) ^ if r & 1 != 0 { poly } else { 0 };
        i += 1;
    }
    r
}
const fn keys(poly: u64, bytes: usize) -> [u64; 2] {
    [power(poly, 8 * bytes + 63), power(poly, 8 * bytes - 1)]
}

fn word(bytes: &[u8]) -> [u64; 2] {
    let (a, b) = bytes[..16].split_at(8);
    [a, b].map(|half| u64::from_le_bytes(half.try_into().unwrap()))
}

// One body for both instruction sets. Each supplies the conversions, and
// step(x, keys, y), which folds x forward and adds y.
macro_rules! folded {
    ($poly:ident, $state:ident, $bytes:ident, $load:expr, $store:expr, $step:expr) => {{
        let (load, store, step) = ($load, $store, $step);
        let far = load(const { keys($poly, STRIDE) });
        let near = load(const { keys($poly, 16) });
        let mut groups = $bytes.chunks_exact(STRIDE);
        let first = groups.next().unwrap();
        let [a, b] = word(first);
        let mut lanes = [
            load([a ^ $state, b]),
            load(word(&first[16..])),
            load(word(&first[32..])),
            load(word(&first[48..])),
        ];
        for group in groups.by_ref() {
            for (lane, part) in lanes.iter_mut().zip(group.chunks_exact(16)) {
                *lane = step(*lane, far, load(word(part)));
            }
        }
        let [x, rest @ ..] = lanes;
        let mut x = x;
        for y in rest {
            x = step(x, near, y);
        }
        let mut tail = [0; 16];
        for (out, half) in tail.chunks_exact_mut(8).zip(store(x)) {
            out.copy_from_slice(&half.to_le_bytes());
        }
        (tail, groups.remainder())
    }};
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq")]
fn multiply<const POLY: u64>(state: u64, bytes: &[u8]) -> ([u8; 16], &[u8]) {
    use core::arch::x86_64::*;
    folded!(
        POLY,
        state,
        bytes,
        |w: [u64; 2]| _mm_set_epi64x(w[1] as i64, w[0] as i64),
        |x: __m128i| [
            _mm_cvtsi128_si64(x) as u64,
            _mm_cvtsi128_si64(_mm_unpackhi_epi64(x, x)) as u64
        ],
        |x: __m128i, k: __m128i, y: __m128i| _mm_xor_si128(
            _mm_xor_si128(
                _mm_clmulepi64_si128::<0x00>(x, k),
                _mm_clmulepi64_si128::<0x11>(x, k)
            ),
            y
        )
    )
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon,aes")]
fn multiply<const POLY: u64>(state: u64, bytes: &[u8]) -> ([u8; 16], &[u8]) {
    use core::arch::aarch64::*;
    folded!(
        POLY,
        state,
        bytes,
        |w: [u64; 2]| vcombine_u64(vcreate_u64(w[0]), vcreate_u64(w[1])),
        |x: uint64x2_t| [vgetq_lane_u64::<0>(x), vgetq_lane_u64::<1>(x)],
        |x: uint64x2_t, k: uint64x2_t, y: uint64x2_t| {
            let (x, k) = (vreinterpretq_p64_u64(x), vreinterpretq_p64_u64(k));
            let low = vmull_p64(vgetq_lane_p64::<0>(x), vgetq_lane_p64::<0>(k));
            let high = vmull_high_p64(x, k);
            veorq_u64(
                veorq_u64(vreinterpretq_u64_p128(low), vreinterpretq_u64_p128(high)),
                y,
            )
        }
    )
}

/// Fold complete stripes into one word, leaving a short suffix.
#[allow(unsafe_code)]
fn fold<const POLY: u64>(state: u64, bytes: &[u8]) -> Option<([u8; 16], &[u8])> {
    if bytes.len() < LEAST {
        return None;
    }
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("pclmulqdq") {
        // SAFETY: the processor has the one feature multiply enables
        // beyond the x86-64 baseline. The function itself is safe code.
        return Some(unsafe { multiply::<POLY>(state, bytes) });
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon")
        && std::arch::is_aarch64_feature_detected!("aes")
    {
        // SAFETY: the processor has both features multiply enables. The
        // function itself is safe code.
        return Some(unsafe { multiply::<POLY>(state, bytes) });
    }
    None
}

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
