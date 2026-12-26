//! How much of each pixel of a picture a letter covers, 0 to `FULL`, packed for a message: the rows
//! one after another, as runs of one value. A byte holds the value above and the run's length below:
//! 0 to 14 for a run of 1 to 15, and 15 for one of 16 and as many more as the next byte says.
use alloc::vec::Vec;

/// A pixel that a letter covers whole.
pub const FULL: u8 = 15;
/// The most bytes of coverage that an operation carries.
pub const MAX_BYTES: usize = 32 << 10;

/// Pack values from 0 to `FULL`.
pub fn pack(levels: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for run in levels.chunk_by(|a, b| a == b) {
        for part in run.chunks(16 + 255) {
            let value = part[0].min(FULL) << 4;
            match part.len() {
                n @ 1..=15 => bytes.push(value | (n - 1) as u8),
                n => bytes.extend_from_slice(&[value | 15, (n - 16) as u8]),
            }
        }
    }
    bytes
}

/// The runs that `bytes` hold: each one's value and length. Bytes that end within a run end there.
pub fn runs(bytes: &[u8]) -> impl Iterator<Item = (u8, usize)> + '_ {
    let mut bytes = bytes.iter();
    core::iter::from_fn(move || {
        let byte = *bytes.next()?;
        let more = usize::from(byte & 15);
        Some((byte >> 4, if more < 15 { more + 1 } else { 16 + usize::from(*bytes.next()?) }))
    })
}

/// Whether `bytes` hold a value for each pixel of a picture of that size, and nothing after them.
pub fn fits(bytes: &[u8], width: u16, height: u16) -> bool {
    let whole = bytes.len() <= MAX_BYTES && {
        // A run's second byte is there.
        let mut i = 0;
        while i < bytes.len() { i += if bytes[i] & 15 == 15 { 2 } else { 1 }; }
        i == bytes.len()
    };
    whole && width > 0 && height > 0 && runs(bytes).map(|(_, n)| n).sum::<usize>() == usize::from(width) * usize::from(height)
}
