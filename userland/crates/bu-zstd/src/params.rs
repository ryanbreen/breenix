//! Compression parameters, as zstd(1) names them in "Advanced compression options".

/// The settings of one match search. Logs are powers of two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params {
    pub window: u32,
    pub chain: u32,
    pub hash: u32,
    pub search: u32,
    pub min_match: u32,
    /// The length that ends a search from strategy 7, and the step between
    /// samples for strategy 1.
    pub target: u32,
    /// 1 to 9, from fastest to strongest.
    pub strategy: u32,
}

pub const MAX_LEVEL: i32 = 22;
pub const MIN_LEVEL: i32 = -131072;
const NAMES: [&str; 9] = [
    "fast", "dfast", "greedy", "lazy", "lazy2", "btlazy2", "btopt", "btultra", "btultra2",
];

// What zstd 1.5.7 prints with --show-default-cparams, in the same order: for
// inputs over 256 KiB or of unknown size, then up to 256 KiB, 128 KiB, and
// 16 KiB. The first row is --fast=1; the others are levels 1 to 22.
type Row = [u32; 7];
const LARGE: [Row; 23] = [
    [19, 12, 13, 1, 6, 1, 1],
    [19, 13, 14, 1, 7, 0, 1],
    [20, 15, 16, 1, 6, 0, 1],
    [21, 16, 17, 1, 5, 0, 2],
    [21, 18, 18, 1, 5, 0, 2],
    [21, 18, 19, 3, 5, 2, 3],
    [21, 18, 19, 3, 5, 4, 4],
    [21, 19, 20, 4, 5, 8, 4],
    [21, 19, 20, 4, 5, 16, 5],
    [22, 20, 21, 4, 5, 16, 5],
    [22, 21, 22, 5, 5, 16, 5],
    [22, 21, 22, 6, 5, 16, 5],
    [22, 22, 23, 6, 5, 32, 5],
    [22, 22, 22, 4, 5, 32, 6],
    [22, 22, 23, 5, 5, 32, 6],
    [22, 23, 23, 6, 5, 32, 6],
    [22, 22, 22, 5, 5, 48, 7],
    [23, 23, 22, 5, 4, 64, 7],
    [23, 23, 22, 6, 3, 64, 8],
    [23, 24, 22, 7, 3, 256, 9],
    [25, 25, 23, 7, 3, 256, 9],
    [26, 26, 24, 7, 3, 512, 9],
    [27, 27, 25, 9, 3, 999, 9],
];
const UP_TO_256K: [Row; 23] = [
    [18, 12, 13, 1, 5, 1, 1],
    [18, 13, 14, 1, 6, 0, 1],
    [18, 14, 14, 1, 5, 0, 2],
    [18, 16, 16, 1, 4, 0, 2],
    [18, 16, 17, 3, 5, 2, 3],
    [18, 17, 18, 5, 5, 2, 3],
    [18, 18, 19, 3, 5, 4, 4],
    [18, 18, 19, 4, 4, 4, 4],
    [18, 18, 19, 4, 4, 8, 5],
    [18, 18, 19, 5, 4, 8, 5],
    [18, 18, 19, 6, 4, 8, 5],
    [18, 18, 19, 5, 4, 12, 6],
    [18, 19, 19, 7, 4, 12, 6],
    [18, 18, 19, 4, 4, 16, 7],
    [18, 18, 19, 4, 3, 32, 7],
    [18, 18, 19, 6, 3, 128, 7],
    [18, 19, 19, 6, 3, 128, 8],
    [18, 19, 19, 8, 3, 256, 8],
    [18, 19, 19, 6, 3, 128, 9],
    [18, 19, 19, 8, 3, 256, 9],
    [18, 19, 19, 10, 3, 512, 9],
    [18, 19, 19, 12, 3, 512, 9],
    [18, 19, 19, 13, 3, 999, 9],
];
const UP_TO_128K: [Row; 23] = [
    [17, 12, 12, 1, 5, 1, 1],
    [17, 12, 13, 1, 6, 0, 1],
    [17, 13, 15, 1, 5, 0, 1],
    [17, 15, 16, 2, 5, 0, 2],
    [17, 17, 17, 2, 4, 0, 2],
    [17, 16, 17, 3, 4, 2, 3],
    [17, 16, 17, 3, 4, 4, 4],
    [17, 16, 17, 3, 4, 8, 5],
    [17, 16, 17, 4, 4, 8, 5],
    [17, 16, 17, 5, 4, 8, 5],
    [17, 16, 17, 6, 4, 8, 5],
    [17, 17, 17, 5, 4, 8, 6],
    [17, 18, 17, 7, 4, 12, 6],
    [17, 18, 17, 3, 4, 12, 7],
    [17, 18, 17, 4, 3, 32, 7],
    [17, 18, 17, 6, 3, 256, 7],
    [17, 18, 17, 6, 3, 128, 8],
    [17, 18, 17, 8, 3, 256, 8],
    [17, 18, 17, 10, 3, 512, 8],
    [17, 18, 17, 5, 3, 256, 9],
    [17, 18, 17, 7, 3, 512, 9],
    [17, 18, 17, 9, 3, 512, 9],
    [17, 18, 17, 11, 3, 999, 9],
];
const UP_TO_16K: [Row; 23] = [
    [14, 12, 13, 1, 5, 1, 1],
    [14, 14, 15, 1, 5, 0, 1],
    [14, 14, 15, 1, 4, 0, 1],
    [14, 14, 15, 2, 4, 0, 2],
    [14, 14, 14, 4, 4, 2, 3],
    [14, 14, 14, 3, 4, 4, 4],
    [14, 14, 14, 4, 4, 8, 5],
    [14, 14, 14, 6, 4, 8, 5],
    [14, 14, 14, 8, 4, 8, 5],
    [14, 15, 14, 5, 4, 8, 6],
    [14, 15, 14, 9, 4, 8, 6],
    [14, 15, 14, 3, 4, 12, 7],
    [14, 15, 14, 4, 3, 24, 7],
    [14, 15, 14, 5, 3, 32, 8],
    [14, 15, 15, 6, 3, 64, 8],
    [14, 15, 15, 7, 3, 256, 8],
    [14, 15, 15, 5, 3, 48, 9],
    [14, 15, 15, 6, 3, 128, 9],
    [14, 15, 15, 7, 3, 256, 9],
    [14, 15, 15, 8, 3, 256, 9],
    [14, 15, 15, 8, 3, 512, 9],
    [14, 15, 15, 9, 3, 512, 9],
    [14, 15, 15, 10, 3, 999, 9],
];

impl Params {
    /// The parameters of `level` for an input of `size` bytes, when that is
    /// known or guessed. Level 0 is the default level, 3.
    pub fn new(level: i32, size: Option<u64>) -> Self {
        let level = if level == 0 { 3 } else { level };
        let size = size.filter(|&n| n != 0);
        let table = match size {
            Some(..=0x4000) => &UP_TO_16K,
            Some(..=0x20000) => &UP_TO_128K,
            Some(..=0x40000) => &UP_TO_256K,
            _ => &LARGE,
        };
        let row = table[level.clamp(0, MAX_LEVEL) as usize];
        let mut p = Self {
            window: row[0],
            chain: row[1],
            hash: row[2],
            search: row[3],
            min_match: row[4],
            target: if level < 0 {
                level.unsigned_abs().min(MIN_LEVEL.unsigned_abs())
            } else {
                row[5]
            },
            strategy: row[6],
        };
        if let Some(n) = size {
            // An input smaller than the window needs no larger tables.
            let log = bits_for(n).clamp(6, 31);
            if log < p.window {
                p.window = log.max(10);
                p.hash = p.hash.min(log + 1);
                p.chain = p.chain.min(log + u32::from(p.strategy >= 6));
            }
        }
        p
    }

    pub fn strategy_name(&self) -> &'static str {
        NAMES[self.strategy as usize - 1]
    }

    /// The ranges the manual gives.
    pub fn valid(&self) -> bool {
        (10..=31).contains(&self.window)
            && (6..=30).contains(&self.chain)
            && (6..=30).contains(&self.hash)
            && (1..=30).contains(&self.search)
            && (3..=7).contains(&self.min_match)
            && self.target <= 128 << 10
            && (1..=9).contains(&self.strategy)
    }
}

/// The smallest power of two, as a log, that is at least `n`.
pub(crate) fn bits_for(n: u64) -> u32 {
    64 - n.saturating_sub(1).leading_zeros()
}

/// Long-distance matching, which finds long repeats across the whole window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Long {
    pub hash: u32,
    pub min_match: u32,
    pub bucket: u32,
    /// One position in 2^rate is stored.
    pub rate: u32,
}

impl Long {
    pub fn new(window: u32) -> Self {
        Self {
            hash: 20,
            min_match: 64,
            bucket: 3,
            rate: window.saturating_sub(20).min(7),
        }
    }

    pub fn valid(&self) -> bool {
        (6..=30).contains(&self.hash)
            && (4..=4096).contains(&self.min_match)
            && (1..=8).contains(&self.bucket)
            && self.bucket <= self.hash
            && self.rate <= 25
    }
}
