//! Per-file diagnostics. Layout follows bzip2 1.0.8-6 captures (suite README).
use bu_bzip2::{decode_observed, encode_observed, DecodeError, Meter};
use std::io::{self, Read, Write};

struct Count<T>(T, u64);

impl<T: Read> Read for Count<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1 += n as u64;
        Ok(n)
    }
}

impl<T: Write> Write for Count<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1 += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub fn encode(input: impl Read, out: impl Write, level: u8, verbose: u8) -> io::Result<()> {
    let mut input = Count(input, 0);
    let mut out = Count(out, 0);
    let mut number = 0u64;
    let mut combined = 0;
    encode_observed(&mut input, &mut out, level, |block| {
        number += 1;
        combined = block.combined;
        if verbose >= 2 {
            eprint!(
                "\n    block {number}: crc = {:#010x}, combined CRC = {combined:#010x}, size = {}",
                block.crc, block.size
            );
        }
        if verbose >= 3 {
            eprint!(
                "\n      {} in block, {} after MTF & 1-2 coding, {}+2 syms in use",
                block.size, block.symbols, block.alphabet
            );
            eprint!(
                "\n      {} Huffman tables, BWT origin {}",
                block.tables, block.origin
            );
        }
    })?;
    if verbose >= 2 {
        eprint!("\n    final combined CRC = {combined:#010x}\n   ");
    }
    let (n, m) = (input.1, out.1);
    if n == 0 {
        eprintln!(" no data compressed.");
    } else {
        let ratio = n as f64 / m as f64;
        eprintln!(
            "{ratio:6.3}:1, {:6.3} bits/byte, {:5.2}% saved, {n} in, {m} out.",
            8.0 * m as f64 / n as f64,
            100.0 * (1.0 - m as f64 / n as f64)
        );
    }
    Ok(())
}

pub fn decode(
    input: impl Read,
    out: impl Write,
    meter: &mut Meter,
    small: bool,
    verbose: u8,
) -> Result<bool, DecodeError> {
    let result = decode_observed(input, out, meter, small, |number, stored, actual| {
        if let Some(n) = number {
            eprint!("\n    [{n}: huff+mtf rt+rld");
            if verbose >= 3 {
                eprint!(" {{{stored:#010x}, {actual:#010x}}}");
            }
            eprint!("]");
        } else if verbose >= 3 {
            eprint!("\n    combined CRCs: stored = {stored:#010x}, computed = {actual:#010x}");
        }
    });
    eprint!("\n    ");
    result
}
