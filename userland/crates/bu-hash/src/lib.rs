//! Streaming file checksums. Each engine keeps fixed-size state between updates.
//! MD5 and SHA-1 are for compatibility with existing checksums.
#![forbid(unsafe_code)]
mod blake2b;
mod crc;
mod md5;
mod sha;
mod sha3;

pub trait Digest {
    /// Feed the next bytes. An empty slice has no effect.
    fn update(&mut self, data: &[u8]);
    /// Consume the state and return raw digest bytes (big-endian for CRCs).
    fn finish(self: Box<Self>) -> Vec<u8>;
}

/// Select by cksum algorithm name and optional output length in bits.
/// sha2 and sha3 require 224, 256, 384 or 512. blake2b accepts whole
/// bytes up to 512 bits (default). Fixed-size names take no length.
/// Returns None for an unsupported name or length combination.
pub fn new(name: &str, bits: Option<usize>) -> Option<Box<dyn Digest>> {
    Some(match (name, bits) {
        ("crc", None) => Box::new(crc::Crc::posix()),
        ("crc32b", None) => Box::new(crc::Crc::reflected()),
        ("md5", None) => Box::new(md5::Md5::new()),
        ("sha1", None) => Box::new(sha::Sha::new(160)),
        ("sha224", None) => Box::new(sha::Sha::new(224)),
        ("sha256", None) => Box::new(sha::Sha::new(256)),
        ("sha384", None) => Box::new(sha::Sha::new(384)),
        ("sha512", None) => Box::new(sha::Sha::new(512)),
        ("sha512-256", None) => Box::new(sha::Sha::truncated()),
        ("sha2", Some(n @ (224 | 256 | 384 | 512))) => Box::new(sha::Sha::new(n)),
        ("sha3", Some(n @ (224 | 256 | 384 | 512))) => Box::new(sha3::Sha3::new(n / 8)),
        ("blake2b", None | Some(0)) => Box::new(blake2b::Blake::new(64)),
        ("blake2b", Some(n @ 8..=512)) if n % 8 == 0 => Box::new(blake2b::Blake::new(n / 8)),
        _ => return None,
    })
}
