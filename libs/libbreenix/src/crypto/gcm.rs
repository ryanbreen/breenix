//! AES-GCM Authenticated Encryption with Associated Data (NIST SP 800-38D)
//!
//! Provides AES-128-GCM and AES-256-GCM encryption and decryption using the GHASH universal
//! hash function over GF(2^128) and AES in CTR mode.

use super::ct::ct_eq;
use super::aes::{Aes128, Aes256};

#[cfg(all(target_arch = "aarch64", any(test, feature = "std")))]
mod arm;
#[cfg(all(target_arch = "x86_64", feature = "std"))]
mod x86;

enum BlockCipher {
    Aes128(Aes128),
    Aes256(Aes256),
    #[cfg(all(target_arch = "aarch64", any(test, feature = "std")))]
    ArmAes256(arm::Aes256),
    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    X86Aes256(x86::Aes256),
}

impl BlockCipher {
    fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        match self {
            Self::Aes128(cipher) => cipher.encrypt_blocks(blocks),
            Self::Aes256(cipher) => cipher.encrypt_blocks(blocks),
            #[cfg(all(target_arch = "aarch64", any(test, feature = "std")))]
            Self::ArmAes256(cipher) => cipher.encrypt_blocks(blocks),
            #[cfg(all(target_arch = "x86_64", feature = "std"))]
            Self::X86Aes256(cipher) => cipher.encrypt_blocks(blocks),
        }
    }
}

/// Reduction polynomial for GF(2^128): x^128 + x^7 + x^2 + x + 1.
/// Represented as the high byte 0xe1 in big-endian (MSB-first) format.
const R: u128 = 0xe1 << 120;

/// Multiply two elements in GF(2^128) using bit-by-bit schoolbook multiplication.
///
/// The field uses the reduction polynomial x^128 + x^7 + x^2 + x + 1.
/// Both inputs and the output are 128-bit values in big-endian (MSB-first) byte order.
pub fn ghash_multiply(x: &[u8; 16], h: &[u8; 16]) -> [u8; 16] {
    let mut x = u128::from_be_bytes(*x);
    let mut v = u128::from_be_bytes(*h);
    let mut product = 0;

    // Walk the bits in the order specified by SP 800-38D. Each mask is
    // either all zeros or all ones, so the loop has no data-dependent branches.
    for _ in 0..128 {
        let select = 0u128.wrapping_sub(x >> 127);
        product ^= v & select;
        x <<= 1;

        let reduce = 0u128.wrapping_sub(v & 1);
        v = (v >> 1) ^ (R & reduce);
    }
    product.to_be_bytes()
}

/// XOR a 16-byte block into an accumulator in place.
fn xor_block(acc: &mut [u8; 16], block: &[u8; 16]) {
    for i in 0..16 {
        acc[i] ^= block[i];
    }
}

/// Compute GHASH over associated data and ciphertext.
///
/// GHASH is defined as:
///   1. Process AAD in 16-byte blocks (zero-padded to block boundary)
///   2. Process ciphertext in 16-byte blocks (zero-padded to block boundary)
///   3. Process a final block containing the bit lengths of AAD and ciphertext
///      as 64-bit big-endian integers.
///
/// Each step: XOR the block into the accumulator, then multiply by H.
pub fn ghash(h: &[u8; 16], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let mut acc = [0u8; 16];

    // Process AAD blocks
    let mut offset = 0;
    while offset < aad.len() {
        let mut block = [0u8; 16];
        let remaining = aad.len() - offset;
        let copy_len = if remaining >= 16 { 16 } else { remaining };
        block[..copy_len].copy_from_slice(&aad[offset..offset + copy_len]);
        // Remaining bytes stay zero (padding)

        xor_block(&mut acc, &block);
        acc = ghash_multiply(&acc, h);
        offset += 16;
    }

    // Process ciphertext blocks
    offset = 0;
    while offset < ciphertext.len() {
        let mut block = [0u8; 16];
        let remaining = ciphertext.len() - offset;
        let copy_len = if remaining >= 16 { 16 } else { remaining };
        block[..copy_len].copy_from_slice(&ciphertext[offset..offset + copy_len]);

        xor_block(&mut acc, &block);
        acc = ghash_multiply(&acc, h);
        offset += 16;
    }

    xor_block(&mut acc, &length_block(aad.len(), ciphertext.len()));
    ghash_multiply(&acc, h)
}

/// Final GHASH block: 64-bit big-endian bit lengths.
fn length_block(aad: usize, ciphertext: usize) -> [u8; 16] {
    let mut block = [0u8; 16];
    block[..8].copy_from_slice(&((aad as u64) * 8).to_be_bytes());
    block[8..].copy_from_slice(&((ciphertext as u64) * 8).to_be_bytes());
    block
}

/// Increment the rightmost 32 bits of a 16-byte counter block (big-endian).
fn increment_counter(counter: &mut [u8; 16]) {
    let ctr = u32::from_be_bytes([counter[12], counter[13], counter[14], counter[15]]);
    let incremented = ctr.wrapping_add(1);
    let bytes = incremented.to_be_bytes();
    counter[12] = bytes[0];
    counter[13] = bytes[1];
    counter[14] = bytes[2];
    counter[15] = bytes[3];
}

/// AES-128-GCM and AES-256-GCM authenticated encryption and decryption.
pub struct AesGcm {
    cipher: BlockCipher,
}

impl AesGcm {
    /// Create a new AES-GCM instance with the given 128-bit key.
    pub fn new(key: &[u8; 16]) -> Self {
        AesGcm {
            cipher: BlockCipher::Aes128(Aes128::new(key)),
        }
    }

    /// Create AES-256-GCM with a 32-byte key (NIST SP 800-38D).
    pub fn new256(key: &[u8; 32]) -> Self {
        #[cfg(all(target_arch = "aarch64", feature = "std"))]
        if arm::available() {
            // SAFETY: run-time detection reported both AES and PMULL.
            return unsafe { Self::new256_arm(key) };
        }
        #[cfg(all(target_arch = "x86_64", feature = "std"))]
        if let Some(cipher) = x86::Aes256::new(key) {
            return Self { cipher: BlockCipher::X86Aes256(cipher) };
        }
        Self::new256_software(key)
    }

    /// Whether this instance uses hardware AES and carry-less multiplication.
    pub fn uses_cpu_instructions(&self) -> bool {
        match self.cipher {
            #[cfg(all(target_arch = "aarch64", any(test, feature = "std")))]
            BlockCipher::ArmAes256(_) => true,
            #[cfg(all(target_arch = "x86_64", feature = "std"))]
            BlockCipher::X86Aes256(_) => true,
            _ => false,
        }
    }

    fn new256_software(key: &[u8; 32]) -> Self {
        Self { cipher: BlockCipher::Aes256(Aes256::new(key)) }
    }

    #[cfg(all(target_arch = "aarch64", any(test, feature = "std")))]
    unsafe fn new256_arm(key: &[u8; 32]) -> Self {
        Self { cipher: BlockCipher::ArmAes256(unsafe { arm::Aes256::new(key) }) }
    }

    /// H = AES_K(0^128), J0 = IV || 0x00000001, and AES_K(J0) for the tag.
    fn setup(&self, iv: &[u8; 12]) -> ([u8; 16], [u8; 16], [u8; 16]) {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        let mut blocks = [[0u8; 16], j0];
        self.cipher.encrypt_blocks(&mut blocks);
        (blocks[0], j0, blocks[1])
    }

    /// CTR keystream from inc32(J0), four counter blocks per AES pass.
    fn apply_ctr(&self, j0: &[u8; 16], data: &mut [u8]) {
        #[cfg(all(target_arch = "aarch64", any(test, feature = "std")))]
        if let BlockCipher::ArmAes256(cipher) = &self.cipher {
            cipher.apply_ctr(j0, data);
            return;
        }
        #[cfg(all(target_arch = "x86_64", feature = "std"))]
        if let BlockCipher::X86Aes256(cipher) = &self.cipher {
            cipher.apply_ctr(j0, data);
            return;
        }

        let mut counter = *j0;
        let mut keystream = [[0u8; 16]; 4];
        for chunk in data.chunks_mut(64) {
            let blocks = chunk.len().div_ceil(16);
            for block in &mut keystream[..blocks] {
                increment_counter(&mut counter);
                *block = counter;
            }
            self.cipher.encrypt_blocks(&mut keystream[..blocks]);
            for (index, byte) in chunk.iter_mut().enumerate() {
                *byte ^= keystream[index / 16][index % 16];
            }
        }
    }

    fn ghash(&self, h: &[u8; 16], aad: &[u8], data: &[u8]) -> [u8; 16] {
        #[cfg(all(target_arch = "aarch64", any(test, feature = "std")))]
        if let BlockCipher::ArmAes256(cipher) = &self.cipher {
            return cipher.ghash(h, aad, data);
        }
        #[cfg(all(target_arch = "x86_64", feature = "std"))]
        if let BlockCipher::X86Aes256(cipher) = &self.cipher {
            return cipher.ghash(h, aad, data);
        }
        ghash(h, aad, data)
    }

    /// Encrypt `data` in place and return the authentication tag.
    pub fn encrypt_in_place(&self, iv: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        let (h, j0, encrypted_j0) = self.setup(iv);
        self.apply_ctr(&j0, data);
        let mut tag = self.ghash(&h, aad, data);
        for (byte, mask) in tag.iter_mut().zip(encrypted_j0) {
            *byte ^= mask;
        }
        tag
    }

    /// Verify the tag, then decrypt `data` in place. On a mismatch the
    /// ciphertext is left untouched and `false` is returned.
    pub fn decrypt_in_place(&self, iv: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8; 16]) -> bool {
        let (h, j0, encrypted_j0) = self.setup(iv);
        let mut expected = self.ghash(&h, aad, data);
        for (byte, mask) in expected.iter_mut().zip(encrypted_j0) {
            *byte ^= mask;
        }
        if !ct_eq(&expected, tag) {
            return false;
        }
        self.apply_ctr(&j0, data);
        true
    }

    /// Encrypt plaintext with associated data, producing ciphertext and an authentication tag.
    ///
    /// - `iv`: 12-byte initialization vector (nonce). Must be unique per encryption.
    /// - `aad`: additional authenticated data (authenticated but not encrypted).
    /// - `plaintext`: data to encrypt.
    /// - `ciphertext`: output buffer, must be at least `plaintext.len()` bytes.
    /// - `tag`: output 16-byte authentication tag.
    pub fn encrypt(
        &self,
        iv: &[u8; 12],
        aad: &[u8],
        plaintext: &[u8],
        ciphertext: &mut [u8],
        tag: &mut [u8; 16],
    ) {
        assert!(
            ciphertext.len() >= plaintext.len(),
            "ciphertext buffer too small"
        );
        let output = &mut ciphertext[..plaintext.len()];
        output.copy_from_slice(plaintext);
        *tag = self.encrypt_in_place(iv, aad, output);
    }

    /// Decrypt ciphertext with associated data, verifying the authentication tag.
    ///
    /// Returns `true` if the tag is valid and decryption succeeded, `false` otherwise.
    /// If the tag is invalid, the plaintext buffer contents are zeroed.
    ///
    /// - `iv`: 12-byte initialization vector (nonce).
    /// - `aad`: additional authenticated data.
    /// - `ciphertext`: data to decrypt.
    /// - `tag`: 16-byte authentication tag to verify.
    /// - `plaintext`: output buffer, must be at least `ciphertext.len()` bytes.
    pub fn decrypt(
        &self,
        iv: &[u8; 12],
        aad: &[u8],
        ciphertext: &[u8],
        tag: &[u8; 16],
        plaintext: &mut [u8],
    ) -> bool {
        assert!(
            plaintext.len() >= ciphertext.len(),
            "plaintext buffer too small"
        );
        let output = &mut plaintext[..ciphertext.len()];
        output.copy_from_slice(ciphertext);
        if self.decrypt_in_place(iv, aad, output, tag) {
            return true;
        }
        output.fill(0);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // NIST GCM AES-256 known-answer case: key, IV and plaintext bytes are 0x00.
    #[test]
    fn aes256_gcm_known_answer() {
        let cipher = AesGcm::new256(&[0; 32]);
        let mut encrypted = [0; 16];
        let mut tag = [0; 16];
        cipher.encrypt(&[0; 12], &[], &[0; 16], &mut encrypted, &mut tag);
        assert_eq!(encrypted.to_vec(), hex_to_bytes("cea7403d4d606b6e074ec5d3baf39d18"));
        assert_eq!(tag.to_vec(), hex_to_bytes("d0d1c8a799996bf0265b98b5d48ab919"));
        let mut plain = [1; 16];
        assert!(cipher.decrypt(&[0; 12], &[], &encrypted, &tag, &mut plain));
        assert_eq!(plain, [0; 16]);
    }

    // DEV-311(4a): the backend follows the CPU, not the target OS, so this host
    // (not Breenix) takes the AES/PMULL path when it has them.
    #[cfg(all(target_arch = "aarch64", feature = "std"))]
    #[test]
    fn new256_picks_the_cpu_backend_wherever_the_cpu_has_it() {
        let detected = std::arch::is_aarch64_feature_detected!("aes")
            && std::arch::is_aarch64_feature_detected!("pmull");
        assert_eq!(AesGcm::new256(&[7; 32]).uses_cpu_instructions(), detected);
    }

    #[cfg(target_arch = "aarch64")]
    fn arm_cipher(key: &[u8; 32]) -> Option<AesGcm> {
        if std::arch::is_aarch64_feature_detected!("aes")
            && std::arch::is_aarch64_feature_detected!("pmull")
        {
            // SAFETY: runtime detection confirmed both instruction sets.
            Some(unsafe { AesGcm::new256_arm(key) })
        } else {
            None
        }
    }

    #[test]
    fn aes256_gcm_cavp_vectors() {
        // NIST SP 800-38D companion gcmEncryptExtIV256.rsp, Count = 0
        // for each (PTlen, AADlen) group, with 96-bit IV and 128-bit tag.
        for (key, iv, aad, plain, expected, tag) in [
            (
                "b52c505a37d78eda5dd34f20c22540ea1b58963cf8e5bf8ffa85f9f2492505b4",
                "516c33929df5a3284ff463d7",
                "",
                "",
                "",
                "bdc1ac884d332457a1d2664f168c76f0",
            ),
            (
                "31bdadd96698c204aa9ce1448ea94ae1fb4a9a0b3c9d773b51bb1822666b8f22",
                "0d18e06c7c725ac9e362e1ce",
                "",
                "2db5168e932556f8089a0622981d017d",
                "fa4362189661d163fcd6a56d8bf0405a",
                "d636ac1bbedd5cc3ee727dc2ab4a9489",
            ),
            (
                "24501ad384e473963d476edcfe08205237acfd49b5b8f33857f8114e863fec7f",
                "9ff18563b978ec281b3f2794",
                "adb5ec720ccf9898500028bf34afccbcaca126ef",
                "27f348f9cdc0c5bd5e66b1ccb63ad920ff2219d14e8d631b3872265cf117ee8675\
                 7accb158bd9abb3868fdc0d0b074b5f01b2c",
                "eb7cb754c824e8d96f7c6d9b76c7d26fb874ffbf1d65c6f64a698d839b0b0614\
                 5dae82057ad55994cf59ad7f67c0fa5e85fab8",
                "bc95c532fecc594c36d1550286a7a3f0",
            ),
        ] {
            let key = hex_to_bytes(key).try_into().unwrap();
            let iv = hex_to_bytes(iv).try_into().unwrap();
            let aad = hex_to_bytes(aad);
            let plain = hex_to_bytes(plain);
            let expected = hex_to_bytes(expected);
            let tag: [u8; 16] = hex_to_bytes(tag).try_into().unwrap();
            let check = |cipher: AesGcm| {
                let mut data = plain.clone();
                assert_eq!(cipher.encrypt_in_place(&iv, &aad, &mut data), tag);
                assert_eq!(data, expected);
                assert!(cipher.decrypt_in_place(&iv, &aad, &mut data, &tag));
                assert_eq!(data, plain);
            };
            check(AesGcm::new256_software(&key));
            #[cfg(target_arch = "aarch64")]
            if let Some(cipher) = arm_cipher(&key) {
                check(cipher);
            }
            #[cfg(all(target_arch = "x86_64", feature = "std"))]
            check(AesGcm::new256(&key));
        }
    }

    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    #[test]
    fn aes256_gcm_x86_dispatch_matches_cpuid() {
        let expected = std::arch::is_x86_feature_detected!("aes")
            && std::arch::is_x86_feature_detected!("pclmulqdq");
        assert_eq!(AesGcm::new256(&[7; 32]).uses_cpu_instructions(), expected);
    }

    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    #[test]
    fn aes256_gcm_x86_matches_software() {
        let key = core::array::from_fn(|i| (i * 71 + 13) as u8);
        let software = AesGcm::new256_software(&key);
        let selected = AesGcm::new256(&key);
        for (size, aad_size) in [(0, 19), (1, 0), (15, 1), (16, 16), (17, 17),
                                (63, 0), (64, 17), (65, 31), (65_553, 19)] {
            let iv = core::array::from_fn(|i| (size + 19 * i) as u8);
            let aad: Vec<_> = (0..aad_size).map(|i| (i * 31 + 11) as u8).collect();
            let plaintext: Vec<_> = (0..size).map(|i| ((i * 47) ^ (i >> 8)) as u8).collect();
            let mut expected = plaintext.clone();
            let mut data = plaintext.clone();
            let tag = software.encrypt_in_place(&iv, &aad, &mut expected);
            assert_eq!(selected.encrypt_in_place(&iv, &aad, &mut data), tag, "size {size}");
            assert_eq!(data, expected, "size {size}");

            let mut bad_tag = tag;
            bad_tag[size % 16] ^= 1;
            assert!(!selected.decrypt_in_place(&iv, &aad, &mut data, &bad_tag));
            assert_eq!(data, expected, "bad tag exposed plaintext at size {size}");
            assert!(selected.decrypt_in_place(&iv, &aad, &mut data, &tag));
            assert_eq!(data, plaintext, "size {size}");
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn aes256_gcm_arm_matches_software() {
        if arm_cipher(&[0; 32]).is_none() {
            return;
        }
        let mut seed = 0xd3e2_40ac_ea4e_17c5u64;
        let mut fill = |bytes: &mut [u8]| {
            for byte in bytes {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *byte = seed as u8;
            }
        };
        for size in 0..=160 {
            let mut key = [0; 32];
            let mut iv = [0; 12];
            let mut aad = vec![0; 1 + 2 * (size % 40)];
            let mut plain = vec![0; size];
            fill(&mut key);
            fill(&mut iv);
            fill(&mut aad);
            fill(&mut plain);
            let software = AesGcm::new256_software(&key);
            let arm = arm_cipher(&key).unwrap();
            let mut expected = plain.clone();
            let mut data = plain.clone();
            let mut tag = software.encrypt_in_place(&iv, &aad, &mut expected);
            assert_eq!(arm.encrypt_in_place(&iv, &aad, &mut data), tag, "size {size}");
            assert_eq!(data, expected, "size {size}");
            assert!(arm.decrypt_in_place(&iv, &aad, &mut data, &tag));
            assert_eq!(data, plain, "size {size}");

            tag[size % 16] ^= 1;
            data.copy_from_slice(&expected);
            assert!(!arm.decrypt_in_place(&iv, &aad, &mut data, &tag));
            assert_eq!(data, expected, "bad tag exposed plaintext at size {size}");
        }
    }

    /// Helper: parse a hex string into a Vec<u8>.
    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        let hex = hex.replace(' ', "");
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    /// NIST SP 800-38D Test Case 1: AES-128-GCM with empty plaintext and empty AAD.
    #[test]
    fn test_nist_aes128_gcm_empty() {
        let key = [0u8; 16];
        let iv = [0u8; 12];
        let aad: &[u8] = &[];
        let plaintext: &[u8] = &[];

        let expected_tag = hex_to_bytes("58e2fccefa7e3061367f1d57a4e7455a");

        let gcm = AesGcm::new(&key);
        let mut ciphertext = vec![0u8; plaintext.len()];
        let mut tag = [0u8; 16];
        gcm.encrypt(&iv, aad, plaintext, &mut ciphertext, &mut tag);

        assert_eq!(ciphertext.len(), 0);
        assert_eq!(&tag[..], &expected_tag[..], "Tag mismatch for NIST test case 1");

        // Verify decryption
        let mut decrypted = vec![0u8; ciphertext.len()];
        let valid = gcm.decrypt(&iv, aad, &ciphertext, &tag, &mut decrypted);
        assert!(valid, "Decryption should succeed with correct tag");
    }

    /// NIST SP 800-38D Test Case 3: AES-128-GCM with data, no AAD.
    #[test]
    fn test_nist_aes128_gcm_with_data() {
        let key = hex_to_bytes("feffe9928665731c6d6a8f9467308308");
        let iv = hex_to_bytes("cafebabefacedbaddecaf888");
        let plaintext = hex_to_bytes(
            "d9313225f88406e5a55909c5aff5269a\
             86a7a9531534f7da2e4c303d8a318a72\
             1c3c0c95956809532fcf0e2449a6b525\
             b16aedf5aa0de657ba637b391aafd255",
        );
        let aad: &[u8] = &[];
        let expected_ciphertext = hex_to_bytes(
            "42831ec2217774244b7221b784d0d49c\
             e3aa212f2c02a4e035c17e2329aca12e\
             21d514b25466931c7d8f6a5aac84aa05\
             1ba30b396a0aac973d58e091473f5985",
        );
        let expected_tag = hex_to_bytes("4d5c2af327cd64a62cf35abd2ba6fab4");

        let key_arr: [u8; 16] = key.try_into().unwrap();
        let iv_arr: [u8; 12] = iv.try_into().unwrap();

        let gcm = AesGcm::new(&key_arr);
        let mut ciphertext = vec![0u8; plaintext.len()];
        let mut tag = [0u8; 16];
        gcm.encrypt(&iv_arr, aad, &plaintext, &mut ciphertext, &mut tag);

        assert_eq!(
            &ciphertext[..],
            &expected_ciphertext[..],
            "Ciphertext mismatch for NIST test case 3"
        );
        assert_eq!(
            &tag[..],
            &expected_tag[..],
            "Tag mismatch for NIST test case 3"
        );

        // Verify decryption
        let mut decrypted = vec![0u8; ciphertext.len()];
        let valid = gcm.decrypt(&iv_arr, aad, &ciphertext, &tag, &mut decrypted);
        assert!(valid, "Decryption should succeed with correct tag");
        assert_eq!(
            &decrypted[..],
            &plaintext[..],
            "Decrypted plaintext mismatch"
        );
    }

    /// Verify that decryption fails with a tampered tag.
    #[test]
    fn test_decrypt_rejects_bad_tag() {
        let key = [0u8; 16];
        let iv = [0u8; 12];
        let aad: &[u8] = &[];
        let plaintext = b"hello world!!!!!"; // 16 bytes

        let gcm = AesGcm::new(&key);
        let mut ciphertext = vec![0u8; plaintext.len()];
        let mut tag = [0u8; 16];
        gcm.encrypt(&iv, aad, plaintext, &mut ciphertext, &mut tag);

        // Tamper with the tag
        tag[0] ^= 0xff;

        let mut decrypted = vec![0u8; ciphertext.len()];
        let valid = gcm.decrypt(&iv, aad, &ciphertext, &tag, &mut decrypted);
        assert!(!valid, "Decryption should fail with tampered tag");
        // Plaintext buffer should be zeroed on failure
        assert_eq!(&decrypted[..], &[0u8; 16][..], "Plaintext should be zeroed on auth failure");
    }

    /// Verify that decryption fails with tampered ciphertext.
    #[test]
    fn test_decrypt_rejects_tampered_ciphertext() {
        let key = hex_to_bytes("feffe9928665731c6d6a8f9467308308");
        let iv = hex_to_bytes("cafebabefacedbaddecaf888");
        let plaintext = hex_to_bytes(
            "d9313225f88406e5a55909c5aff5269a\
             86a7a9531534f7da2e4c303d8a318a72\
             1c3c0c95956809532fcf0e2449a6b525\
             b16aedf5aa0de657ba637b391aafd255",
        );

        let key_arr: [u8; 16] = key.try_into().unwrap();
        let iv_arr: [u8; 12] = iv.try_into().unwrap();

        let gcm = AesGcm::new(&key_arr);
        let mut ciphertext = vec![0u8; plaintext.len()];
        let mut tag = [0u8; 16];
        gcm.encrypt(&iv_arr, &[], &plaintext, &mut ciphertext, &mut tag);

        // Tamper with the ciphertext
        ciphertext[0] ^= 0x01;

        let mut decrypted = vec![0u8; ciphertext.len()];
        let valid = gcm.decrypt(&iv_arr, &[], &ciphertext, &tag, &mut decrypted);
        assert!(!valid, "Decryption should fail with tampered ciphertext");
    }
}
