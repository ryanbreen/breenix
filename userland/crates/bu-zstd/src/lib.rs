//! RFC 8878 frames. Each block is at most 128 KiB.
#![forbid(unsafe_code)]
use std::{
    ffi::OsStr,
    io::{self, Read, Result, Write},
    os::unix::ffi::OsStrExt,
};
mod checksum;
mod decode;
mod encode;
mod entropy;
use checksum::Hash;
pub use decode::decode;
pub use encode::encode;

/// Decode recognized frames and pass other input through as zstdcat does.
pub fn cat(input: impl Read, mut out: impl Write) -> Result<()> {
    use io::BufRead;
    let mut input = io::BufReader::new(input);
    if is_plain(input.fill_buf()?) {
        io::copy(&mut input, &mut out)?;
        out.flush()
    } else {
        decode(input, out)
    }
}

/// Whether `cat` copies data that begin with these bytes unchanged. Four
/// bytes are enough.
pub fn is_plain(head: &[u8]) -> bool {
    !head.starts_with(&MAGIC.to_le_bytes()) && !matches!(head, [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..])
}

pub fn filter(file: &OsStr, out: impl Write) -> Result<()> {
    if file == "-" {
        cat(io::stdin().lock(), out)
    } else {
        cat(std::fs::File::open(file)?, out)
    }
}

/// zstd's line for an input it cannot stat. `reason` is the errno text.
/// zstd, unzstd, zstdcat, and zstdgrep report as zstd; names stay raw bytes.
pub fn cannot_stat(file: &OsStr, reason: &str) -> Vec<u8> {
    [
        b"zstd: can't stat ",
        file.as_bytes(),
        b" : ",
        reason.as_bytes(),
        b" -- ignored \n",
    ]
    .concat()
}

/// zstd's line for an input that failed after it was opened.
pub fn failed(file: &OsStr, reason: &str) -> Vec<u8> {
    let name = if file == "-" {
        b"/*stdin*\\".as_slice()
    } else {
        file.as_bytes()
    };
    [b"zstd: ", name, b": ", reason.as_bytes(), b" \n"].concat()
}

const BLOCK: usize = 128 << 10;
const MAGIC: u32 = 0xfd2fb528;
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Zstandard frame")
}
/// The input does not start with a frame.
#[derive(Debug)]
struct Unsupported;
impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unsupported format")
    }
}
impl std::error::Error for Unsupported {}
fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, Unsupported)
}
/// True when `e` reports input that does not start with a Zstandard frame.
pub fn is_unsupported(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<Unsupported>())
}
fn check(ok: bool) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(invalid())
    }
}
fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (head, tail) = b.split_at_checked(n).ok_or_else(invalid)?;
    *b = tail;
    Ok(head)
}
fn num(b: &mut &[u8], n: usize) -> Result<usize> {
    Ok(take(b, n)?
        .iter()
        .rev()
        .fold(0, |a, &x| a * 256 + x as usize))
}

// RFC 8878 tables 16 and 17. Each range ends where the next begins.
const LL: &[usize] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536, 131072,
];
const ML: &[usize] = &[
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515, 1027,
    2051, 4099, 8195, 16387, 32771, 65539, 131075,
];
fn width(table: &[usize], sym: usize) -> usize {
    (table[sym + 1] - table[sym]).ilog2() as usize
}

#[derive(Clone, Copy, Default)]
struct Cell {
    symbol: usize,
    base: usize,
    bits: usize,
}
#[derive(Default)]
struct Table {
    log: usize,
    cells: Vec<Cell>,
}
impl Table {
    // Section 4.1.1. Reserve low-probability slots at the top, scatter
    // positive counts, then divide the successor range among occurrences.
    fn build(counts: &[i32], log: usize) -> Self {
        let size = 1 << log;
        let mut cells = vec![Cell::default(); size];
        let mut end = size;
        for (sym, &n) in counts.iter().enumerate() {
            if n < 0 {
                end -= 1;
                cells[end].symbol = sym;
            }
        }
        let mut p = 0;
        let step = size / 2 + size / 8 + 3;
        for (sym, &n) in counts.iter().enumerate() {
            for _ in 0..n {
                cells[p].symbol = sym;
                loop {
                    p = (p + step) % size;
                    if p < end {
                        break;
                    }
                }
            }
        }
        let mut ranks: Vec<_> = counts.iter().map(|n| n.unsigned_abs() as usize).collect();
        for c in &mut cells {
            let rank = &mut ranks[c.symbol];
            c.bits = log - rank.ilog2() as usize;
            c.base = (*rank << c.bits) - size;
            *rank += 1;
        }
        Self { log, cells }
    }
    fn predefined(i: usize) -> Self {
        match i {
            0 => Self::build(
                &[
                    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3,
                    2, 1, 1, 1, 1, 1, -1, -1, -1, -1,
                ],
                6,
            ),
            1 => Self::build(
                &[
                    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1,
                    -1, -1, -1,
                ],
                5,
            ),
            _ => Self::build(
                &[
                    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
                    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
                    -1, -1,
                ],
                6,
            ),
        }
    }
}
