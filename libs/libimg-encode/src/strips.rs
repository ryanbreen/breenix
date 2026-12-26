//! A PNG of RGB pixels that is written some rows at a time, so that a picture of any size takes no more memory than its
//! file and a few of its rows. RFC 1951 sections 3.2.3 to 3.2.6, and PNG section 9.2 for the filter Up.
use crate::deflate::Bits;
use crate::{dimensions, write_chunk, Picture, SIGNATURE};
use alloc::{vec, vec::Vec};
use libimg::png::PngError;

/// How much of the picture's data goes into one chunk, at the least.
const CHUNK: usize = 1 << 16;

/// A picture's width and height, its rows from the top, some whole ones at a time as RGB bytes, and what gives the chunks
/// that come after it once the last of them is written.
impl<Rows: Iterator<Item = Vec<u8>>, More: FnOnce() -> Vec<([u8; 4], Vec<u8>)>> Picture for (u32, u32, Rows, More) {
    fn file(self) -> Result<Vec<u8>, PngError> {
        let (width, height, rows, more) = self;
        let mut strips = Strips::new(width, height)?;
        for rgb in rows { strips.rows(&rgb)?; }
        strips.finish(&more())
    }
}

struct Strips {
    out: Vec<u8>,
    bits: Bits,
    wide: usize,
    rows_left: usize,
    /// The row above the next one.
    above: Vec<u8>,
    adler: (u32, u32),
}
impl Strips {
    fn new(width: u32, height: u32) -> Result<Self, PngError> {
        dimensions(width, height)?;
        let mut out = SIGNATURE.to_vec();
        let mut header = [0; 13];
        header[..4].copy_from_slice(&width.to_be_bytes());
        header[4..8].copy_from_slice(&height.to_be_bytes());
        (header[8], header[9]) = (8, 2);
        write_chunk(&mut out, b"IHDR", &header);
        let mut bits = Bits::new();
        bits.bytes.extend_from_slice(&[0x78, 0x01]);
        let wide = width as usize * 3;
        Ok(Self { out, bits, wide, rows_left: height as usize, above: vec![0; wide], adler: (1, 0) })
    }
    /// The next rows, as RGB bytes. Refused unless they are whole ones that the picture still lacks.
    fn rows(&mut self, rgb: &[u8]) -> Result<(), PngError> {
        let count = rgb.len() / self.wide;
        if count * self.wide != rgb.len() || count > self.rows_left { return Err(PngError::BadHeader); }
        self.rows_left -= count;
        let mut raw = Vec::with_capacity(rgb.len() + count);
        for row in rgb.chunks_exact(self.wide) {
            raw.push(2);
            raw.extend(row.iter().zip(&self.above).map(|(now, above)| now.wrapping_sub(*above)));
            self.above.copy_from_slice(row);
        }
        for part in raw.chunks(3800) {
            for &byte in part { self.adler.0 += u32::from(byte); self.adler.1 += self.adler.0; }
            self.adler = (self.adler.0 % 65521, self.adler.1 % 65521);
        }
        let before = self.bits.mark();
        self.bits.put(2, 3);
        self.bits.matches(&raw);
        self.bits.symbol(256);
        if self.bits.bytes.len() - before.0 > raw.len() + raw.len() / 8192 + 8 {
            // Colors without a pattern are shorter as they are.
            self.bits.reset(before);
            for part in raw.chunks(65535) {
                self.bits.put(0, 3);
                self.bits.align();
                let n = part.len() as u16;
                self.bits.bytes.extend_from_slice(&n.to_le_bytes());
                self.bits.bytes.extend_from_slice(&(!n).to_le_bytes());
                self.bits.bytes.extend_from_slice(part);
            }
        }
        if self.bits.bytes.len() >= CHUNK { self.flush(); }
        Ok(())
    }
    fn flush(&mut self) {
        write_chunk(&mut self.out, b"IDAT", &self.bits.bytes);
        self.bits.bytes.clear();
    }
    /// The file, with more chunks after the picture. Refused while the picture lacks rows.
    fn finish(mut self, more: &[([u8; 4], Vec<u8>)]) -> Result<Vec<u8>, PngError> {
        if self.rows_left != 0 { return Err(PngError::BadHeader); }
        self.bits.put(3, 3);
        self.bits.symbol(256);
        self.bits.align();
        self.bits.bytes.extend_from_slice(&(self.adler.1 << 16 | self.adler.0).to_be_bytes());
        self.flush();
        for (name, body) in more { write_chunk(&mut self.out, name, body); }
        write_chunk(&mut self.out, b"IEND", &[]);
        Ok(self.out)
    }
}
