//! AArch64 Cryptographic Extension backend. The key schedule comes from FIPS 197,
//! GHASH from SP 800-38D, and the instruction semantics from Arm DDI 0487.

use core::arch::aarch64::*;

use super::length_block;
use crate::crypto::aes::aes256_expand_key;

/// Whether this process may run AESE and PMULL, decided at run time on Breenix
/// and Linux alike, so the same source picks the same backend on the same CPU.
/// Breenix: its AT_HWCAP word, whose AES and PMULL bits follow the Linux
/// ARM64 assignment (`auxv::arm`). Elsewhere: std's run-time detection.
#[cfg(all(target_os = "breenix", feature = "std"))]
pub(super) fn available() -> bool {
    use crate::auxv::{
        arm::{HWCAP_AES, HWCAP_PMULL},
        AT_HWCAP,
    };

    extern "C" {
        fn getauxval(kind: u64) -> u64;
    }

    // SAFETY: getauxval reads libc's copy of the kernel-supplied auxiliary vector.
    let capabilities = unsafe { getauxval(AT_HWCAP) };
    let required = HWCAP_AES | HWCAP_PMULL;
    capabilities & required == required
}

#[cfg(all(not(target_os = "breenix"), feature = "std"))]
pub(super) fn available() -> bool {
    std::arch::is_aarch64_feature_detected!("aes")
        && std::arch::is_aarch64_feature_detected!("pmull")
}

pub(super) struct Aes256 {
    round_keys: [[u8; 16]; 15],
}

impl Aes256 {
    /// The caller must verify that this process can use both AES and PMULL.
    pub(super) unsafe fn new(key: &[u8; 32]) -> Self {
        Self {
            round_keys: aes256_expand_key(key),
        }
    }

    pub(super) fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        // SAFETY: construction requires AES and PMULL support.
        unsafe { encrypt_blocks(&self.round_keys, blocks) }
    }

    pub(super) fn apply_ctr(&self, j0: &[u8; 16], data: &mut [u8]) {
        // SAFETY: construction requires AES and PMULL support.
        unsafe { apply_ctr(&self.round_keys, j0, data) }
    }

    pub(super) fn ghash(&self, h: &[u8; 16], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
        // SAFETY: construction requires AES and PMULL support.
        unsafe { ghash(h, aad, ciphertext) }
    }
}

#[inline]
#[target_feature(enable = "aes")]
fn encrypt<const N: usize>(
    keys: &[uint8x16_t; 15],
    mut states: [uint8x16_t; N],
) -> [uint8x16_t; N] {
    // AESE XORs the key before SubBytes and ShiftRows. MixColumns follows for
    // the first 13 rounds. The final AESE is followed by the closing key XOR.
    for &key in &keys[..13] {
        for state in &mut states {
            *state = vaesmcq_u8(vaeseq_u8(*state, key));
        }
    }
    states.map(|state| veorq_u8(vaeseq_u8(state, keys[13]), keys[14]))
}

#[inline]
#[target_feature(enable = "aes")]
fn load_keys(keys: &[[u8; 16]; 15]) -> [uint8x16_t; 15] {
    // SAFETY: every array element supplies 16 readable bytes.
    core::array::from_fn(|i| unsafe { vld1q_u8(keys[i].as_ptr()) })
}

#[target_feature(enable = "aes")]
fn encrypt_blocks(keys: &[[u8; 16]; 15], blocks: &mut [[u8; 16]]) {
    let keys = load_keys(keys);
    for block in blocks {
        // SAFETY: block contains 16 readable and writable bytes.
        unsafe {
            let [state] = encrypt(&keys, [vld1q_u8(block.as_ptr())]);
            vst1q_u8(block.as_mut_ptr(), state);
        }
    }
}

#[inline]
#[target_feature(enable = "aes")]
fn xor_ctr4(keys: &[uint8x16_t; 15], nonce: uint32x4_t, counter: u32, chunk: &mut [u8; 64]) {
    let counters = [0, 1, 2, 3].map(|offset| {
        vreinterpretq_u8_u32(vsetq_lane_u32::<3>(
            counter.wrapping_add(offset).to_be(),
            nonce,
        ))
    });
    let masks = encrypt(keys, counters);
    for (block, mask) in chunk.chunks_exact_mut(16).zip(masks) {
        // SAFETY: chunks_exact_mut supplies 16 readable and writable bytes.
        unsafe {
            let data = vld1q_u8(block.as_ptr());
            vst1q_u8(block.as_mut_ptr(), veorq_u8(data, mask));
        }
    }
}

#[target_feature(enable = "aes")]
fn apply_ctr(keys: &[[u8; 16]; 15], j0: &[u8; 16], data: &mut [u8]) {
    let keys = load_keys(keys);
    // SAFETY: J0 supplies 16 readable bytes. Lane 3 is replaced by inc32(J0).
    let nonce = vreinterpretq_u32_u8(unsafe { vld1q_u8(j0.as_ptr()) });
    let mut counter = u32::from_be_bytes(j0[12..].try_into().unwrap()).wrapping_add(1);
    let (chunks, tail) = data.as_chunks_mut::<64>();
    for chunk in chunks {
        xor_ctr4(&keys, nonce, counter, chunk);
        counter = counter.wrapping_add(4);
    }
    if !tail.is_empty() {
        let mut padded = [0; 64];
        padded[..tail.len()].copy_from_slice(tail);
        xor_ctr4(&keys, nonce, counter, &mut padded);
        tail.copy_from_slice(&padded[..tail.len()]);
    }
}

#[inline]
#[target_feature(enable = "aes")]
fn multiply(a: poly64x2_t, b: poly64x2_t) -> poly64x2_t {
    let low = vmull_p64(vgetq_lane_p64::<0>(a), vgetq_lane_p64::<0>(b));
    let high = vmull_high_p64(a, b);
    let cross = vmull_p64(
        vgetq_lane_p64::<0>(a) ^ vgetq_lane_p64::<1>(a),
        vgetq_lane_p64::<0>(b) ^ vgetq_lane_p64::<1>(b),
    ) ^ low
        ^ high;
    let low = low ^ (cross << 64);
    let high = high ^ (cross >> 64);

    // x^128 = x^7 + x^2 + x + 1. Fold the high half into the low half,
    // then fold the at most seven overflow coefficients once more.
    let top = vmull_p64((high >> 64) as u64, 0x87);
    let reduced =
        low ^ (top << 64) ^ vmull_p64(high as u64, 0x87) ^ vmull_p64((top >> 64) as u64, 0x87);
    vreinterpretq_p64_u64(vcombine_u64(
        vcreate_u64(reduced as u64),
        vcreate_u64((reduced >> 64) as u64),
    ))
}

#[inline]
#[target_feature(enable = "aes")]
fn poly_block(block: &[u8; 16]) -> poly64x2_t {
    // SP 800-38D puts the coefficient of x^0 in the first byte's MSB.
    // PMULL puts it in the first lane's LSB, so reflect bits within each byte.
    // SAFETY: block supplies 16 readable bytes.
    vreinterpretq_p64_u8(vrbitq_u8(unsafe { vld1q_u8(block.as_ptr()) }))
}

#[inline]
#[target_feature(enable = "aes")]
fn hash_block(acc: poly64x2_t, h: poly64x2_t, block: &[u8; 16]) -> poly64x2_t {
    let mixed = veorq_u8(
        vreinterpretq_u8_p64(acc),
        vreinterpretq_u8_p64(poly_block(block)),
    );
    multiply(vreinterpretq_p64_u8(mixed), h)
}

#[target_feature(enable = "aes")]
fn ghash(h: &[u8; 16], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let h = poly_block(h);
    let mut acc = vreinterpretq_p64_u64(vdupq_n_u64(0));
    for data in [aad, ciphertext] {
        let (blocks, tail) = data.as_chunks::<16>();
        for block in blocks {
            acc = hash_block(acc, h, block);
        }
        if !tail.is_empty() {
            let mut padded = [0; 16];
            padded[..tail.len()].copy_from_slice(tail);
            acc = hash_block(acc, h, &padded);
        }
    }
    acc = hash_block(acc, h, &length_block(aad.len(), ciphertext.len()));
    let mut out = [0; 16];
    // SAFETY: out supplies 16 writable bytes.
    unsafe { vst1q_u8(out.as_mut_ptr(), vrbitq_u8(vreinterpretq_u8_p64(acc))) };
    out
}
