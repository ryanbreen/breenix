//! Streaming RFC 1950, 1951, and 1952 codecs. Gzip uses little-endian
//! integers. The zlib dictionary identifier and Adler-32 are big-endian.
#![forbid(unsafe_code)]
use std::io::{self, BufRead, Read, Write};
mod deflate;
mod framing;
mod inflate;
mod zip;
pub use framing::{decode, decode_member, encode, encode_rsyncable, Stats};
pub use zip::{first_member, unzip};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Raw,
    Zlib,
    Gzip,
}

/// Decode budget in header bytes, blocks, symbols, and copied bytes.
#[derive(Default)]
pub struct Work {
    limit: Option<u64>,
    pub steps: u64,
}
impl Work {
    pub fn limited(limit: u64) -> Self {
        Self {
            limit: Some(limit),
            steps: 0,
        }
    }
    #[inline(always)]
    pub fn charge(&mut self, n: u64) -> io::Result<()> {
        self.steps = self.steps.saturating_add(n);
        if self.limit.is_some_and(|x| self.steps > x) {
            return Err(invalid("decoder step limit exceeded"));
        }
        Ok(())
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn corrupt() -> io::Error {
    invalid("invalid compressed data--format violated")
}
fn read<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

// RFC 1951 §§3.2.5–7. The last length code represents 258 alone.
const WINDOW: usize = 32768;
const LENGTH: [usize; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
fn dist_extra(index: usize) -> u8 {
    (index as u8 / 2).saturating_sub(1)
}
const ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];
const FIXED: [u8; 288] = {
    let mut a = [8; 288];
    let mut i = 144;
    while i < 280 {
        a[i] = if i < 256 { 9 } else { 7 };
        i += 1;
    }
    a
};

// RFC 1951 §§3.1.1 and 3.2.2. Reverse canonical codes once for
// little-endian bit buffers. Reject oversubscribed and incomplete trees,
// except a single one-bit symbol or an unused distance alphabet (§3.2.7).
fn canonical(lengths: &[u8], complete: bool) -> io::Result<Vec<u16>> {
    let mut counts = [0u32; 16];
    for &len in lengths {
        if len > 0 {
            counts[len as usize] += 1;
        }
    }
    let mut next = [0u32; 16];
    for i in 1..=15 {
        next[i] = (next[i - 1] + counts[i - 1]) * 2;
    }
    let end = next[15] + counts[15];
    if end != 32768 && (complete || !(end == 0 || (end == 16384 && counts[1] == 1))) {
        return Err(corrupt());
    }
    Ok(lengths
        .iter()
        .map(|&len| {
            if len == 0 {
                return 0;
            }
            let n = &mut next[len as usize];
            let value = (*n as u16).reverse_bits() >> (16 - len);
            *n += 1;
            value
        })
        .collect())
}
