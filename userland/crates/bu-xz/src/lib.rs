//! Streaming LZMA, LZMA2, and XZ. See README.md for the format documents.
#![forbid(unsafe_code)]
use std::io::{self, Read, Write};
mod container;
mod decoder;
mod encoder;
mod model;
pub use container::{inspect, list, Listing};
pub use decoder::check_format;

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
pub const BCJ: &str =
    "BCJ filters are not supported: the .xz format document does not specify their conversions";
pub(crate) const BAD: &str = "Compressed data is corrupt";
pub(crate) const FORMAT: &str = "File format not recognized";
pub(crate) const EOF: &str = "Unexpected end of input";
pub(crate) const UNSUPPORTED: &str = "Unsupported options";
pub(crate) fn error(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
#[inline]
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
    Lzip,
    Raw,
}

/// xz(1), custom compressor filter chains. Use 0 for preset tuning.
#[derive(Default, Clone, Copy)]
pub struct Search {
    pub dict: usize,
    pub depth: usize,
    pub nice: usize,
    pub fast: Option<bool>,
    pub finder: Option<FinderKind>,
}
#[derive(Clone, Copy)]
pub enum FinderKind {
    Hc3,
    Hc4,
    Bt2,
    Bt3,
    Bt4,
}

#[derive(Clone, Copy)]
pub struct Options {
    pub format: Format,
    pub level: u8,
    pub extreme: bool,
    pub threads: usize,
    pub threaded_one: bool,
    /// Bytes. Zero selects unlimited decoding and a 256 MiB worker budget.
    pub memory: usize,
    pub check: u8,
    pub ignore_check: bool,
    pub single: bool,
    pub lzma1: bool,
    pub prop: u8,
    pub delta: [usize; 3],
    pub search: Search,
    pub block_size: usize,
    pub passthrough: bool,
    pub mt_memory: usize,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            format: Format::Auto,
            level: 6,
            extreme: false,
            threads: 0,
            threaded_one: false,
            memory: 0,
            check: 4, // CRC64, xz(1)
            ignore_check: false,
            single: false,
            lzma1: false,
            prop: model::DEFAULT_PROP,
            delta: [0; 3],
            search: Search::default(),
            block_size: 0,
            passthrough: false,
            mt_memory: 0,
        }
    }
}
impl Options {
    // xz(1), preset tables (dictionary log2 and approximate single-worker MiB).
    pub fn dict(self) -> usize {
        if self.search.dict != 0 {
            return self.search.dict;
        }
        1 << [18, 20, 21, 22, 22, 23, 23, 24, 25, 26][self.level as usize]
    }
    fn block(self) -> usize {
        if self.block_size != 0 {
            self.block_size
        } else if !self.threaded() {
            usize::MAX
        } else {
            (3 * self.dict()).max(MIB)
        }
    }
    pub fn encoder_memory(self) -> usize {
        if self.search.dict != 0 || self.search.finder.is_some() {
            // xz(1), match finder memory estimates, rounded up.
            let factor = match self.search.finder {
                Some(FinderKind::Hc3 | FinderKind::Hc4) => 8,
                _ => 12,
            };
            return self.dict() * factor + 2 * MIB;
        }
        let cost = if self.extreme {
            [4, 13, 25, 48, 48, 94, 94, 186, 370, 674]
        } else {
            [3, 9, 17, 32, 48, 94, 94, 186, 370, 674]
        };
        cost[self.level as usize] * MIB
    }
    fn threaded(self) -> bool {
        self.threads != 1 || self.threaded_one
    }
    pub fn worker_memory(self) -> usize {
        let block = if self.threaded() { self.block() } else { 0 };
        self.encoder_memory()
            .saturating_add(block.saturating_mul(3))
    }
    fn workers(self) -> usize {
        let cpu = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8);
        let count = if self.threads == 0 { cpu } else { self.threads };
        let per_worker = self.worker_memory();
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
    #[inline]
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
    mut input: impl Read,
    mut output: impl Write,
    mut opt: Options,
    meter: &mut Meter,
) -> io::Result<()> {
    if opt.level > 9 || opt.search.dict > u32::MAX as usize || opt.delta.iter().any(|&d| d > 256) {
        return Err(error(UNSUPPORTED));
    }
    // Resolve the default before legacy LZMA charges its probability tables.
    if opt.memory == 0 {
        opt.memory = usize::MAX;
    }
    // Keep the buffered decoder in this speed-optimized crate even for
    // callers built for size. Only buffer refills and writes need dispatch.
    decoder::read(&mut input, &mut output, opt, meter)
}
pub fn encode(input: impl Read, output: impl Write, opt: Options) -> io::Result<()> {
    encode_blocks(input, output, opt, &[])
}
/// Each entry gives a block interval. Repeat the last, with 0 meaning EOF.
pub fn encode_blocks(
    input: impl Read,
    output: impl Write,
    opt: Options,
    blocks: &[usize],
) -> io::Result<()> {
    if opt.level > 9
        || opt.format == Format::Lzip
        || !matches!(opt.check, 0 | 1 | 4 | 10)
        || opt.delta.iter().any(|&d| d > 256)
        || !(4096..=1536 * MIB).contains(&opt.dict())
        || opt.search.nice > model::MAX_LEN
        || opt.search.nice == 1
    {
        return Err(error(UNSUPPORTED));
    }
    encoder::write(input, output, opt, blocks)
}
