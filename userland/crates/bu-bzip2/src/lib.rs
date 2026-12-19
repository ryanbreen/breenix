//! Streaming bzip2. Section numbers throughout refer to Joe Tsai,
//! *BZIP2: Format Specification*, revision 2016-03-17.
//! https://raw.githubusercontent.com/dsnet/compress/master/doc/bzip2-format.pdf
#![forbid(unsafe_code)]
mod decode;
mod encode;
mod mtf;
mod sort;

pub use decode::{decode, decode_observed, decode_small, DecodeError, Meter};
pub use encode::{encode, encode_observed, BlockStats};

// §§2.2.2, 2.2.3.1, and 2.2.4. The block size applies after RLE1.
const UNIT: usize = 100_000;
const BLOCK: u64 = 0x314159265359;
const END: u64 = 0x177245385090;
// §2.2.1.5. Two run digits replace rank 0, and EOB ends the block.
const GROUP: usize = 50;
const SYMBOLS: usize = 256 + 2;
const MAX_BITS: usize = 20;
const TABLES: usize = 6;

// §§2.2.1.3 and 2.2.3.2.2 use the same permutation.
fn promote(stack: &mut [u8], rank: usize) -> u8 {
    let byte = stack[rank];
    if rank != 0 {
        stack.copy_within(..rank, 1);
        stack[0] = byte;
    }
    byte
}
