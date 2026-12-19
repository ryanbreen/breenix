//! Streaming archive checksums. Pass the previous result to continue,
//! starting from 0 for CRCs and 1 for Adler-32.
#![forbid(unsafe_code)]
#![no_std]
#[cfg(test)]
extern crate std;
mod fold;

// Kounavis and Berry, ISCC 2005, slicing-by-8. Row n is the contribution
// of one byte followed by n NUL bytes. The two reflected widths share
// the recurrence. CRC-32/BZIP2 uses the opposite bit order.
macro_rules! reflected {
    ($name:ident, $word:ty, $poly:expr, $rows:expr) => {
        static $name: [[$word; 256]; $rows] = {
            let mut rows = [[0; 256]; $rows];
            let mut byte = 0;
            while byte < 256 {
                let mut x = byte as $word;
                let mut row = 0;
                while row < $rows {
                    let mut bit = 0;
                    while bit < 8 {
                        x = (x >> 1) ^ if x & 1 != 0 { $poly } else { 0 };
                        bit += 1;
                    }
                    rows[row][byte] = x;
                    row += 1;
                }
                byte += 1;
            }
            rows
        };
    };
}

// RFC 1952 §8 and The .xz File Format 1.2.1 §6. These CRCs
// complement the state on entry and exit (Cook's CRC catalogue).
const IEEE_POLY: u32 = 0xedb88320;
reflected!(IEEE, u32, IEEE_POLY, 32);
const XZ_POLY: u64 = 0xc96c5795d7870f42;
reflected!(XZ, u64, XZ_POLY, 8);

// Tsai, BZIP2 Format Specification §2.2.3.1. Reflect both sides of
// the table lookup to obtain the forward polynomial 0x04c11db7.
static BZIP: [[u32; 256]; 8] = {
    let mut rows = [[0; 256]; 8];
    let mut row = 0;
    while row < 8 {
        let mut byte = 0;
        while byte < 256 {
            rows[row][byte] = IEEE[row][(byte as u8).reverse_bits() as usize].reverse_bits();
            byte += 1;
        }
        row += 1;
    }
    rows
};

macro_rules! slice {
    ($table:ident, $bytes:expr) => {{
        let [a, b, c, d, e, f, g, h] = $bytes;
        $table[7][a as usize]
            ^ $table[6][b as usize]
            ^ $table[5][c as usize]
            ^ $table[4][d as usize]
            ^ $table[3][e as usize]
            ^ $table[2][f as usize]
            ^ $table[1][g as usize]
            ^ $table[0][h as usize]
    }};
}

/// Reflected IEEE CRC-32 for gzip, zip, and xz.
pub fn crc32(previous: u32, bytes: &[u8]) -> u32 {
    let state = !previous;
    !fold::crc32(state, bytes).unwrap_or_else(|| crc32_tables(state, bytes))
}

fn crc32_tables(mut state: u32, bytes: &[u8]) -> u32 {
    // CRC is linear. Advance each of four independent words by the
    // 32 bytes to its successor. Fold the last group in stream order.
    let mut groups = bytes.chunks_exact(32);
    if let Some(last) = groups.next_back() {
        let mut lanes = [state, 0, 0, 0];
        let stride = &IEEE[24..];
        for group in groups.by_ref() {
            for (lane, chunk) in lanes.iter_mut().zip(group.chunks_exact(8)) {
                let word = u64::from_le_bytes(chunk.try_into().unwrap()) ^ u64::from(*lane);
                *lane = slice!(stride, word.to_le_bytes());
            }
        }
        state = 0;
        for (lane, chunk) in lanes.into_iter().zip(last.chunks_exact(8)) {
            let word = u64::from_le_bytes(chunk.try_into().unwrap()) ^ u64::from(state ^ lane);
            state = slice!(IEEE, word.to_le_bytes());
        }
    }
    let mut chunks = groups.remainder().chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap()) ^ u64::from(state);
        state = slice!(IEEE, word.to_le_bytes());
    }
    for &byte in chunks.remainder() {
        state = state >> 8 ^ IEEE[0][(state as u8 ^ byte) as usize];
    }
    state
}

/// Most significant bit first, for bzip2 block checks.
pub fn crc32_bzip2(previous: u32, bytes: &[u8]) -> u32 {
    let mut state = !previous;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_be_bytes(chunk.try_into().unwrap()) ^ (u64::from(state) << 32);
        state = slice!(BZIP, word.to_be_bytes());
    }
    for &byte in chunks.remainder() {
        state = state << 8 ^ BZIP[0][((state >> 24) as u8 ^ byte) as usize];
    }
    !state
}

/// Reflected CRC-64/XZ.
pub fn crc64(previous: u64, bytes: &[u8]) -> u64 {
    let state = !previous;
    !fold::crc64(state, bytes).unwrap_or_else(|| crc64_tables(state, bytes))
}
fn crc64_tables(mut state: u64, bytes: &[u8]) -> u64 {
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap()) ^ state;
        state = slice!(XZ, word.to_le_bytes());
    }
    for &byte in chunks.remainder() {
        state = state >> 8 ^ XZ[0][(state as u8 ^ byte) as usize];
    }
    state
}

/// RFC 1950 §§2.2 and 8.2 define the modulus, word layout, and
/// maximum number of bytes between reductions for 32-bit sums.
pub fn adler32(previous: u32, bytes: &[u8]) -> u32 {
    let mut low = previous & 0xffff;
    let mut high = previous >> 16;
    for block in bytes.chunks(5552) {
        for &byte in block {
            low += u32::from(byte);
            high += low;
        }
        low %= 65521;
        high %= 65521;
    }
    high << 16 | low
}
