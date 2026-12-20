//! The lzop container and the LZO1X stream inside it.
//!
//! The format comes from experiments on the lzop binary, used as a black box.
//! docs/lzop-format.md states each rule (S for the stream, C for the container)
//! with the experiment behind it, and reference.py repeats the experiments.
#![forbid(unsafe_code)]
mod container;
mod stream;

pub use container::{
    encode, After, Header, Reader, Sizes, Sums, ADLER_PACKED, ADLER_PLAIN, BLOCK, CRC_PACKED,
    CRC_PLAIN, FROM_STDIN, HEADER_CRC, MAGIC, MULTIPART, PATH, TO_STDOUT, UNIX,
};
pub use stream::{compress, decompress, WINDOW};

use std::{fmt, io};

/// Counts decoder work, one step for each instruction and length byte.
/// Callers can charge for work of their own.
pub struct Work {
    limit: u64,
    pub steps: u64,
}

impl Default for Work {
    fn default() -> Self {
        Self::limited(u64::MAX)
    }
}

impl Work {
    pub fn limited(limit: u64) -> Self {
        Self { limit, steps: 0 }
    }

    /// Count one step, or fail at the limit.
    pub fn charge(&mut self) -> Result<(), Error> {
        self.steps += 1;
        if self.steps > self.limit {
            return Err(Error::Limit);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Truncated,
    /// The input does not start with `MAGIC`.
    Magic,
    Header(&'static str),
    /// The sizes of a block contradict each other.
    Block,
    /// A block has more plain bytes than `BLOCK`, the most that lzop reads.
    Large,
    PackedSum,
    PlainSum,
    /// The compressed bytes break a rule of the stream.
    Data,
    Limit,
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::UnexpectedEof => Self::Truncated,
            _ => Self::Io(e),
        }
    }
}

// lzop 1.04 reports these conditions in the same words.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Io(e) => return e.fmt(f),
            Self::Truncated => "unexpected end of file",
            Self::Magic => "not a lzop file",
            Self::Header(reason) => reason,
            Self::Block => "lzop file corrupted",
            Self::Large => "block size too small",
            Self::PackedSum => "Checksum error (lzop file corrupted)",
            Self::PlainSum => "Checksum error",
            Self::Data => "Compressed data violation",
            Self::Limit => "decoder work limit exceeded",
        })
    }
}
