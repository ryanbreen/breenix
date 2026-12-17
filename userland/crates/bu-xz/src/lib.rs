//! Streaming LZMA, LZMA2, and XZ. See README.md for the format documents.
use std::io::{self, Read, Write};
mod container;
mod decoder;
mod encoder;
mod model;
pub use container::{list, Listing};

pub const MIB: usize = 1 << 20;
#[derive(Debug)]
pub struct MemoryNeeded(pub usize);
impl std::fmt::Display for MemoryNeeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Memory usage limit reached")
    }
}
impl std::error::Error for MemoryNeeded {}
pub(crate) const MAGIC: &[u8; 6] = b"\xfd7zXZ\0";
pub(crate) const BCJ: &str = "BCJ filters are not supported: the .xz format document does not specify their conversions";
pub(crate) const BAD: &str = "Compressed data is corrupt";
pub(crate) const FORMAT: &str = "File format not recognized";
pub(crate) const EOF: &str = "Unexpected end of input";
pub(crate) const UNSUPPORTED: &str = "Unsupported options";
pub(crate) fn error(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
pub(crate) fn require(ok: bool) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(error(BAD))
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Format {
    Auto,
    Xz,
    Lzma,
}

#[derive(Clone, Copy)]
pub struct Options {
    pub format: Format,
    pub level: u8,
    pub extreme: bool,
    pub threads: usize,
    /// Bytes. Zero selects unlimited decoding and a 256 MiB worker budget.
    pub memory: usize,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            format: Format::Auto,
            level: 6,
            extreme: false,
            threads: 0,
            memory: 0,
        }
    }
}
impl Options {
    // xz(1), preset tables (dictionary log2 and approximate single-worker MiB).
    fn dict(self) -> usize {
        1 << [18, 20, 21, 22, 22, 23, 23, 24, 25, 26][self.level as usize]
    }
    fn block(self) -> usize {
        (3 * self.dict()).max(MIB)
    }
    fn workers(self) -> usize {
        let cpu = std::thread::available_parallelism().map_or(1, usize::from);
        let count = if self.threads == 0 { cpu } else { self.threads };
        let cost = if self.extreme {
            [4, 13, 25, 48, 48, 94, 94, 186, 370, 674]
        } else {
            [3, 9, 17, 32, 48, 94, 94, 186, 370, 674]
        };
        let per_worker = cost[self.level as usize] * MIB + 3 * self.block();
        let budget = if self.memory == 0 {
            256 * MIB
        } else {
            self.memory
        };
        count.min(cpu).min(budget / per_worker).max(1)
    }
}

/// Counts input bytes and expanded bytes, including copies within a match.
pub struct Meter {
    pub steps: u64,
    limit: u64,
}
impl Default for Meter {
    fn default() -> Self {
        Self::new(u64::MAX)
    }
}
impl Meter {
    pub fn new(limit: u64) -> Self {
        Self { steps: 0, limit }
    }
    fn charge(&mut self, n: usize) -> io::Result<()> {
        self.steps = self.steps.saturating_add(n as u64);
        if self.steps > self.limit {
            Err(error("Decoder step limit exceeded"))
        } else {
            Ok(())
        }
    }
}
pub fn decode(
    input: impl Read,
    output: impl Write,
    mut opt: Options,
    meter: &mut Meter,
) -> io::Result<()> {
    // Resolve the default before legacy LZMA charges its probability tables.
    if opt.memory == 0 {
        opt.memory = usize::MAX;
    }
    decoder::read(input, output, opt, meter)
}
pub fn encode(input: impl Read, output: impl Write, opt: Options) -> io::Result<()> {
    if opt.level > 9 {
        return Err(error(UNSUPPORTED));
    }
    encoder::write(input, output, opt)
}
