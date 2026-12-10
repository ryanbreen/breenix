//! AES-NI and PCLMULQDQ backend for AES-256-GCM. See FIPS 197 §5.2,
//! SP 800-38D §6.3, and the Intel SDM instruction descriptions.

use core::arch::x86_64::*;

use super::{increment_counter, length_block};

pub(super) struct Aes256 {
    round_keys: [__m128i; 15],
}

impl Aes256 {
    pub(super) fn new(key: &[u8; 32]) -> Option<Self> {
        // Intel SDM: CPUID.01H:ECX bits 25 (AES) and 1 (PCLMULQDQ).
        // The legacy encodings use only XMM state, enabled by the x86-64 userspace ABI.
        const REQUIRED: u32 = (1 << 25) | (1 << 1);
        // SAFETY: CPUID is available in x86-64 mode.
        if unsafe { __cpuid(1) }.ecx & REQUIRED != REQUIRED {
            return None;
        }
        // SAFETY: CPUID confirmed the instructions required by this backend.
        Some(Self {
            round_keys: unsafe { expand_key(key) },
        })
    }

    pub(super) fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        // SAFETY: construction requires AES-NI support.
        unsafe { encrypt_blocks(&self.round_keys, blocks) }
    }

    pub(super) fn apply_ctr(&self, j0: &[u8; 16], data: &mut [u8]) {
        // SAFETY: construction requires AES-NI support.
        unsafe { apply_ctr(&self.round_keys, j0, data) }
    }

    pub(super) fn ghash(&self, h: &[u8; 16], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
        // SAFETY: construction requires PCLMULQDQ support.
        unsafe { ghash(h, aad, ciphertext) }
    }
}

#[inline]
fn load(block: &[u8; 16]) -> __m128i {
    // SAFETY: the array supplies 16 readable bytes. MOVDQU permits an unaligned address.
    unsafe { _mm_loadu_si128(block.as_ptr().cast()) }
}

#[inline]
fn store(block: &mut [u8; 16], value: __m128i) {
    // SAFETY: the array supplies 16 writable bytes. MOVDQU permits an unaligned address.
    unsafe { _mm_storeu_si128(block.as_mut_ptr().cast(), value) }
}

#[inline]
#[target_feature(enable = "sse2")]
fn extend_words(words: __m128i, first_xor: __m128i) -> __m128i {
    // Each new FIPS 197 word XORs its previous value with the new word to
    // its left. A prefix XOR plus a broadcast of the transformed word does all four.
    let prefix = _mm_xor_si128(words, _mm_slli_si128::<4>(words));
    _mm_xor_si128(
        _mm_xor_si128(prefix, _mm_slli_si128::<8>(prefix)),
        first_xor,
    )
}

#[inline]
#[target_feature(enable = "aes")]
fn even_key<const RCON: i32>(even: __m128i, odd: __m128i) -> __m128i {
    // AESKEYGENASSIST lane 3 is RotWord(SubWord(last word)) XOR Rcon.
    extend_words(
        even,
        _mm_shuffle_epi32::<0xff>(_mm_aeskeygenassist_si128::<RCON>(odd)),
    )
}

#[inline]
#[target_feature(enable = "aes")]
fn key_pair<const RCON: i32>(even: __m128i, odd: __m128i) -> (__m128i, __m128i) {
    let even = even_key::<RCON>(even, odd);
    // AES-256's intervening key uses SubWord alone, from lane 2.
    let odd = extend_words(
        odd,
        _mm_shuffle_epi32::<0xaa>(_mm_aeskeygenassist_si128::<0>(even)),
    );
    (even, odd)
}

#[target_feature(enable = "aes")]
fn expand_key(key: &[u8; 32]) -> [__m128i; 15] {
    let (left, right) = key.split_at(16);
    let k0 = load(left.try_into().unwrap());
    let k1 = load(right.try_into().unwrap());
    let (k2, k3) = key_pair::<0x01>(k0, k1);
    let (k4, k5) = key_pair::<0x02>(k2, k3);
    let (k6, k7) = key_pair::<0x04>(k4, k5);
    let (k8, k9) = key_pair::<0x08>(k6, k7);
    let (k10, k11) = key_pair::<0x10>(k8, k9);
    let (k12, k13) = key_pair::<0x20>(k10, k11);
    let k14 = even_key::<0x40>(k12, k13);
    [
        k0, k1, k2, k3, k4, k5, k6, k7, k8, k9, k10, k11, k12, k13, k14,
    ]
}

#[inline]
#[target_feature(enable = "aes")]
fn encrypt<const N: usize>(keys: &[__m128i; 15], mut states: [__m128i; N]) -> [__m128i; N] {
    for state in &mut states {
        *state = _mm_xor_si128(*state, keys[0]);
    }
    for &key in &keys[1..14] {
        for state in &mut states {
            *state = _mm_aesenc_si128(*state, key);
        }
    }
    states.map(|state| _mm_aesenclast_si128(state, keys[14]))
}

#[target_feature(enable = "aes")]
fn encrypt_blocks(keys: &[__m128i; 15], blocks: &mut [[u8; 16]]) {
    let (pairs, tail) = blocks.as_chunks_mut::<2>();
    for pair in pairs {
        let states = encrypt(keys, [load(&pair[0]), load(&pair[1])]);
        for (block, state) in pair.iter_mut().zip(states) {
            store(block, state);
        }
    }
    if let [block] = tail {
        let [state] = encrypt(keys, [load(block)]);
        store(block, state);
    }
}

#[inline]
#[target_feature(enable = "aes")]
fn xor_ctr4(keys: &[__m128i; 15], counter: &mut [u8; 16], chunk: &mut [u8; 64]) {
    let counters = core::array::from_fn::<_, 4, _>(|_| {
        increment_counter(counter);
        load(counter)
    });
    let (blocks, _) = chunk.as_chunks_mut::<16>();
    for (block, mask) in blocks.iter_mut().zip(encrypt(keys, counters)) {
        store(block, _mm_xor_si128(load(block), mask));
    }
}

#[target_feature(enable = "aes")]
fn apply_ctr(keys: &[__m128i; 15], j0: &[u8; 16], data: &mut [u8]) {
    let mut counter = *j0;
    let (chunks, tail) = data.as_chunks_mut::<64>();
    for chunk in chunks {
        xor_ctr4(keys, &mut counter, chunk);
    }
    if !tail.is_empty() {
        let mut padded = [0; 64];
        padded[..tail.len()].copy_from_slice(tail);
        xor_ctr4(keys, &mut counter, &mut padded);
        tail.copy_from_slice(&padded[..tail.len()]);
    }
}

#[inline]
#[target_feature(enable = "sse2")]
fn swap_bits<const SHIFT: i32>(value: __m128i, mask: i8) -> __m128i {
    let mask = _mm_set1_epi8(mask);
    let left = _mm_slli_epi16::<SHIFT>(_mm_and_si128(value, mask));
    let right = _mm_and_si128(_mm_srli_epi16::<SHIFT>(value), mask);
    _mm_or_si128(left, right)
}

#[inline]
#[target_feature(enable = "sse2")]
fn reflect_bytes(value: __m128i) -> __m128i {
    // GHASH puts coefficient x^0 in the first byte's MSB. PCLMULQDQ
    // numbers coefficients from the LSB, so reverse bits inside each byte.
    let value = swap_bits::<1>(value, 0x55);
    let value = swap_bits::<2>(value, 0x33);
    swap_bits::<4>(value, 0x0f)
}

#[inline]
#[target_feature(enable = "pclmulqdq")]
fn multiply(a: __m128i, b: __m128i) -> __m128i {
    // Karatsuba combines the two 64-bit products and the cross term.
    let lo = _mm_clmulepi64_si128::<0x00>(a, b);
    let hi = _mm_clmulepi64_si128::<0x11>(a, b);
    let a_sum = _mm_xor_si128(a, _mm_srli_si128::<8>(a));
    let b_sum = _mm_xor_si128(b, _mm_srli_si128::<8>(b));
    let cross = _mm_xor_si128(
        _mm_clmulepi64_si128::<0x00>(a_sum, b_sum),
        _mm_xor_si128(lo, hi),
    );
    let low = _mm_xor_si128(lo, _mm_slli_si128::<8>(cross));
    let high = _mm_xor_si128(hi, _mm_srli_si128::<8>(cross));

    // x^128 = x^7 + x^2 + x + 1 (0x87 in this representation).
    // Fold high * 0x87 into low, then fold the at most seven overflow bits.
    let modulus = _mm_cvtsi64_si128(0x87);
    let bottom = _mm_clmulepi64_si128::<0x00>(high, modulus);
    let top = _mm_clmulepi64_si128::<0x01>(high, modulus);
    let carry = _mm_clmulepi64_si128::<0x01>(top, modulus);
    _mm_xor_si128(
        _mm_xor_si128(low, bottom),
        _mm_xor_si128(_mm_slli_si128::<8>(top), carry),
    )
}

#[inline]
#[target_feature(enable = "pclmulqdq")]
fn hash_block(acc: __m128i, h: __m128i, block: &[u8; 16]) -> __m128i {
    multiply(_mm_xor_si128(acc, reflect_bytes(load(block))), h)
}

#[target_feature(enable = "pclmulqdq")]
fn ghash(h: &[u8; 16], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let h = reflect_bytes(load(h));
    let mut acc = _mm_setzero_si128();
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
    store(&mut out, reflect_bytes(acc));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::aes::aes256_expand_key;

    #[test]
    fn aes256_key_schedule_agrees_at_every_round() {
        if !std::arch::is_x86_feature_detected!("aes") {
            return;
        }
        for key in [
            [0; 32],
            core::array::from_fn(|i| i as u8),
            core::array::from_fn(|i| (i * 71 + 13) as u8),
        ] {
            // SAFETY: runtime detection confirmed AES-NI.
            let actual = unsafe { expand_key(&key) };
            let expected = aes256_expand_key(&key);
            for (round, (state, expected)) in actual.into_iter().zip(expected).enumerate() {
                let mut actual = [0; 16];
                store(&mut actual, state);
                assert_eq!(actual, expected, "round {round}");
            }
        }
    }
}
