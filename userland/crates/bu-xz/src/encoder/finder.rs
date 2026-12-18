//! Match candidates from direct short prefixes and a chain or tree of
//! suffixes. Tables and tree edges keep the low 32 bits of a one-based
//! position, so the window can slide without revisiting them. A 0 marks
//! an empty entry, and the distance is checked against the window.
use super::*;

const PREFIXES: usize = 1 << 19;
const STAGE: usize = 32;
const NONE: u32 = u32::MAX;

// Distances to the latest suffixes with the same short prefixes and key.
#[derive(Clone, Copy)]
pub(super) struct Heads {
    pub(super) pair: u32,
    pub(super) root: u32,
    short: [u32; 2],
}

// Matches in increasing order of length, each longer than the one before,
// so MAX_LEN entries are enough. A fixed list keeps the walk free
// of calls.
pub(super) struct Candidates {
    list: [[u32; 2]; MAX_LEN],
    pub(super) len: usize,
}
impl Candidates {
    #[inline(always)]
    fn push(&mut self, dist: usize, len: usize) {
        self.list[self.len] = [dist as u32, len as u32];
        self.len += 1;
    }
    #[inline(always)]
    pub(super) fn get(&self, index: usize) -> (usize, usize) {
        let [dist, len] = self.list[index];
        (dist as usize, len as usize)
    }
    #[cfg(test)]
    pub(super) fn all(&self) -> Vec<(usize, usize)> {
        (0..self.len).map(|index| self.get(index)).collect()
    }
}

pub(super) struct Finder {
    pub(super) pairs: Vec<u32>,
    pub(super) heads: Vec<u32>,
    pub(super) split: bool,
    pub(super) prefixes: Vec<u32>,
    links: Vec<u32>,
    pub(super) dict: usize,
    pub(super) depth: usize,
    pub(super) nice: usize,
    width: usize,
    pub(super) tree: bool,
    pub(super) automatic_tree: bool,
    pub(super) children: Vec<[u32; 2]>,
    pub(super) candidates: Candidates,
    pub(super) horizon: usize,
    // Table lookups that ran ahead of the tree walks.
    stage: [Heads; STAGE],
    staged: std::ops::Range<usize>,
}

// Replace a table entry and return the distance to the old one. An entry
// exactly 4 GiB old holds the same 32 bits as the new one.
#[inline(always)]
fn swap(entry: &mut u32, now: u32) -> u32 {
    let old = std::mem::replace(entry, now);
    if old == 0 || old == now {
        NONE
    } else {
        now.wrapping_sub(old)
    }
}

impl Finder {
    pub(super) fn new(o: Options) -> Self {
        // Search budgets are local tuning choices. xz(1) gives the preset
        // order, the dictionary sizes, and the range of useful nice lengths.
        let k = o.level as usize;
        let (depth, nice) = if o.extreme {
            if k == 3 || k == 5 {
                (128, 128)
            } else {
                (256, MAX_LEN)
            }
        } else {
            (
                [4, 8, 16, 32, 40, 48, 64, 80, 96, 128][k],
                [16, 24, 32, 48, 32, 48, 64, 64, 64, 64][k],
            )
        };
        let depth = if o.search.depth == 0 {
            depth
        } else {
            o.search.depth
        };
        let nice = if o.search.nice == 0 {
            nice
        } else {
            o.search.nice
        };
        use FinderKind::*;
        let (tree, width) = match o.search.finder.unwrap_or(Hc3) {
            Hc3 => (false, 3),
            Hc4 => (false, 4),
            Bt2 => (true, 2),
            Bt3 => (true, 3),
            Bt4 => (true, 4),
        };
        Self {
            tree,
            automatic_tree: o.search.finder.is_none() && k >= 4,
            width,
            children: vec![],
            candidates: Candidates {
                list: [[0; 2]; MAX_LEN],
                len: 0,
            },
            horizon: if o.search.fast.unwrap_or(depth < 32) {
                32
            } else {
                256
            },
            pairs: vec![0; 65536],
            heads: vec![0; (o.dict() / 8).clamp(1 << 15, 1 << 20)],
            split: k == 6 && !o.extreme && o.search.finder.is_none() && o.search.dict == 0,
            prefixes: vec![],
            links: vec![],
            dict: o.dict(),
            depth,
            nice,
            stage: [Heads {
                pair: NONE,
                root: NONE,
                short: [NONE; 2],
            }; STAGE],
            staged: 0..0,
        }
    }
    #[inline(always)]
    fn hash(&self, word: u32) -> usize {
        // Multiplicative hash, using the golden ratio fraction.
        (word.wrapping_mul(0x9e3779b9) >> (32 - self.heads.len().ilog2())) as usize
    }
    #[inline(always)]
    fn prefix(word: u32) -> usize {
        (word.wrapping_mul(0x9e3779b9) >> (32 - PREFIXES.ilog2())) as usize
    }
    #[inline(always)]
    fn long_hash(&self, word: u32, fifth: u8) -> usize {
        self.hash(word ^ (u32::from(fifth) * 0x01010101))
    }
    // Look for structure before paying for a trial parse of a full stored
    // packet. A uniform byte distribution alone misses duplicated noise.
    // Check both literal contexts and four-byte repetitions, including
    // matches against previously stored packets in the dictionary.
    pub(super) fn incompressible(&self, data: &[u8], start: usize, base: usize) -> bool {
        let bytes = &data[start..];
        if !self.tree || !self.automatic_tree || bytes.len() < 65536 {
            return false;
        }
        let bytes = &bytes[..65536];
        let mut counts = [0u32; 2048];
        let mut recent = [0u32; 4096];
        let mut hits = 0;
        let mut prev = 0;
        for (j, &b) in bytes.iter().enumerate() {
            counts[(prev << 8) | b as usize] += 1;
            prev = b as usize >> 5;
            if j < 3 {
                continue;
            }
            let word = u32::from_le_bytes(bytes[j - 3..=j].try_into().unwrap());
            let h = word.wrapping_mul(0x9e3779b9) >> 20;
            if std::mem::replace(&mut recent[h as usize], word) == word {
                hits += 1;
            }
            if j % 5 == 3 {
                let at = start + j - 3;
                let h = if self.split && j + 1 < bytes.len() {
                    self.long_hash(word, bytes[j + 1])
                } else {
                    self.hash(word & 0xffffff)
                };
                let d = swap(&mut { self.heads[h] }, (base + at + 1) as u32) as usize;
                if d <= at && d <= self.dict && data[at - d..at - d + 4] == bytes[j - 3..=j] {
                    hits += 1;
                }
            }
            if hits >= 16 {
                return false;
            }
        }
        // 65536 samples in 2048 bins have mean 32. For independent
        // uniform bytes the expected sum of squared deviations is ~65536.
        counts
            .iter()
            .map(|&n| n.abs_diff(32).pow(2) as u64)
            .sum::<u64>()
            < 90000
    }
    #[inline(always)]
    pub(super) fn insert<const STORED: bool>(&mut self, s: &[u8], pos: usize) -> Heads {
        let now = (pos + 1) as u32;
        let mut heads = Heads {
            pair: NONE,
            root: NONE,
            short: [NONE; 2],
        };
        if s.len() >= 2 {
            let key = u16::from_le_bytes([s[0], s[1]]);
            heads.pair = swap(&mut self.pairs[key as usize], now);
            let key = u32::from(key);
            if self.tree && self.split {
                if !STORED && self.prefixes.is_empty() {
                    self.prefixes.resize(2 * PREFIXES, 0);
                }
                if !STORED && s.len() >= 3 {
                    let h = Self::prefix(key | (u32::from(s[2]) << 16));
                    heads.short[0] = swap(&mut self.prefixes[h], now);
                }
                if s.len() >= 4 {
                    let word = u32::from_le_bytes(s[..4].try_into().unwrap());
                    if !STORED {
                        let h = PREFIXES + Self::prefix(word);
                        heads.short[1] = swap(&mut self.prefixes[h], now);
                    }
                    if s.len() >= 5 {
                        let h = self.long_hash(word, s[4]);
                        heads.root = swap(&mut self.heads[h], now);
                    }
                }
            } else if s.len() >= self.width {
                let word = match self.width {
                    2 => key,
                    3 => key | (u32::from(s[2]) << 16),
                    _ => u32::from_le_bytes(s[..4].try_into().unwrap()),
                };
                let h = self.hash(word);
                heads.root = swap(&mut self.heads[h], now);
            }
        }
        if !self.tree {
            let link = heads.root.min(self.dict as u32 + 1);
            if self.links.len() < self.dict {
                self.links.push(link)
            } else {
                self.links[pos % self.dict] = link
            }
        }
        heads
    }
    #[inline(always)]
    fn slot(&self, pos: usize) -> usize {
        if self.dict.is_power_of_two() {
            pos & (self.dict - 1)
        } else {
            pos % self.dict
        }
    }
    // Take the lookups for one position, running up to count of them ahead.
    // The lookups of nearby positions are independent, while a tree walk
    // waits on memory at each step. So take a batch together, then load
    // the roots those walks start from. The loads change no result.
    #[inline(always)]
    pub(super) fn next(&mut self, data: &[u8], at: usize, pos: usize, count: usize) -> Heads {
        if self.staged.is_empty() {
            self.fill(data, at, pos, count);
        }
        let head = self.stage[self.staged.start % STAGE];
        self.staged.start += 1;
        head
    }
    #[inline(never)]
    fn fill(&mut self, data: &[u8], at: usize, pos: usize, count: usize) {
        let count = if self.tree { count.min(STAGE) } else { 1 };
        if self.tree && self.split {
            // The tables are larger than the near caches. A short loop that
            // only loads the entries overlaps more misses than the updates.
            let mut sum = 0;
            for bytes in data[at..].windows(5).take(count) {
                let word = u32::from_le_bytes(bytes[..4].try_into().unwrap());
                sum ^= self.heads[self.long_hash(word, bytes[4])];
                for h in [Self::prefix(word & 0xffffff), PREFIXES + Self::prefix(word)] {
                    sum ^= self.prefixes.get(h).copied().unwrap_or(0);
                }
            }
            std::hint::black_box(sum);
        }
        for k in 0..count {
            self.stage[k] = self.insert::<false>(&data[at + k..], pos + k);
        }
        self.staged = 0..count;
        if !self.tree {
            return;
        }
        let mut sum = 0;
        for (k, head) in self.stage[..count].iter().enumerate() {
            let d = head.root as usize;
            if d <= at + k && d < self.dict {
                let old = self.slot(pos + k - d);
                sum ^= self.children.get(old).map_or(0, |node| node[0]);
                sum ^= u32::from(data[at + k - d]);
            }
        }
        std::hint::black_box(sum);
    }
    // Insert the suffix as a new binary tree root. Partition the old
    // tree along the search path, keeping only in-window children.
    #[cfg(test)]
    pub(super) fn index<const COLLECT: bool>(&mut self, data: &[u8], at: usize, pos: usize) {
        let head = self.insert::<false>(&data[at..], pos);
        self.walk::<COLLECT>(data, at, pos, head)
    }
    pub(super) fn walk<const COLLECT: bool>(
        &mut self,
        data: &[u8],
        at: usize,
        pos: usize,
        head: Heads,
    ) {
        if !self.tree {
            return;
        }
        self.candidates.len = 0;
        // Skipped positions must maintain the same tree, but no parser
        // consumes their candidates or needs matches beyond the key.
        let limit = if COLLECT { MAX_LEN } else { self.nice }.min(data.len() - at);
        let mut best = 2;
        if COLLECT && !self.prefixes.is_empty() {
            // The root will be compared below. Price each distance only
            // once when several prefix lengths found the same suffix.
            for d in head.short {
                let dist = d as usize;
                if dist <= self.dict && dist <= at && (d != head.root || dist == self.dict) {
                    let n = length(data, at, dist, limit);
                    if n > best {
                        self.candidates.push(dist, n);
                        best = n;
                    }
                }
            }
        }
        if self.children.len() <= pos && self.children.len() < self.dict {
            self.children.push([0; 2]);
        }
        let dict = self.dict;
        let slot = self.slot(pos);
        let reach = at.min(dict - 1);
        let now = (pos + 1) as u32;
        let len = self.nice.min(limit);
        let edges = self.children.as_flattened_mut();
        // Edges still waiting for the next older or smaller suffix, and
        // the next older or greater one.
        let mut holes = [2 * slot, 2 * slot + 1];
        // The tree is sorted, so the suffixes left between the two bounds
        // share at least the shorter of their prefixes with this one.
        let mut bounds = [0; 2];
        let mut d = head.root;
        for _ in 0..self.depth {
            let dist = d as usize;
            // An edge exactly 4 GiB old gives 0.
            if dist.wrapping_sub(1) >= reach {
                break;
            }
            let (old, wrapped) = slot.overflowing_sub(dist);
            let old = old.wrapping_add(if wrapped { dict } else { 0 });
            // Fetch both edges while the ordering of the suffixes is
            // still unknown. The current node is older than both holes.
            let node = &edges[2 * old..][..2];
            let (left, right) = (node[0], node[1]);
            let (mut n, mut greater) = compare(data, at, dist, bounds[0].min(bounds[1]), limit);
            if COLLECT && n > best {
                // Suffixes cut short by the end of the buffer are ordered
                // by the bytes known then, so do not offer a length that
                // rests on the tree's order.
                (n, greater) = compare(data, at, dist, 0, limit);
                if n > best {
                    self.candidates.push(dist, n);
                    best = n;
                }
            }
            let entry = now.wrapping_sub(d);
            if n >= len {
                // Replace an equal key, retaining both of its neighbours.
                (edges[holes[0]], edges[holes[1]]) = (left, right);
                return;
            }
            let side = usize::from(greater);
            edges[holes[side]] = entry;
            holes[side] = 2 * old + (side ^ 1);
            bounds[side] = n;
            let next = [right, left][side];
            if next == 0 {
                break;
            }
            d = now.wrapping_sub(next);
        }
        edges[holes[0]] = 0;
        edges[holes[1]] = 0;
    }
    // Record improving matches along a hash chain, up to a nice one.
    pub(super) fn chain(
        &mut self,
        data: &[u8],
        at: usize,
        pos: usize,
        root: u32,
        mut best: usize,
        limit: usize,
    ) {
        let mut d = root as usize;
        self.candidates.len = 0;
        for _ in 0..self.depth {
            if best >= limit || best >= self.nice || d > at || d > self.dict {
                break;
            }
            if data[at + best] == data[at + best - d] {
                let n = length(data, at, d, limit);
                if n > best {
                    self.candidates.push(d, n);
                    best = n;
                }
            }
            d += self.links[(pos - d) % self.dict] as usize;
        }
    }
}

#[inline(always)]
pub(super) fn length(data: &[u8], p: usize, d: usize, limit: usize) -> usize {
    if d > p {
        return 0;
    }
    compare(data, p, d, 0, limit).0
}

// Big-endian words sort like byte strings. The first unequal word
// gives both the common prefix length and the side of the older key.
// The caller has already matched the first n bytes.
#[inline(always)]
fn compare(data: &[u8], p: usize, d: usize, mut n: usize, limit: usize) -> (usize, bool) {
    let a = &data[p..][..limit];
    let b = &data[p - d..][..limit];
    while let (Some(x), Some(y)) = (a[n..].first_chunk(), b[n..].first_chunk()) {
        let (x, y) = (u64::from_be_bytes(*x), u64::from_be_bytes(*y));
        if x != y {
            return (n + (x ^ y).leading_zeros() as usize / 8, y > x);
        }
        n += 8;
    }
    while n < limit && a[n] == b[n] {
        n += 1
    }
    (n, n < limit && b[n] > a[n])
}

// Suffixes indexed just before a refill are ordered by the bytes known at
// the time, so later walks cannot trust the tree to bound a length.
#[test]
fn candidates_survive_suffixes_cut_short_by_a_refill() {
    let mut seed = 1u32;
    let mut data = vec![];
    for _ in 0..60_000 {
        seed = seed.wrapping_mul(0x9e3779b9).rotate_left(13) ^ 0x5bd1e995;
        data.push((seed >> 29 == 0) as u8);
    }
    for split in [false, true] {
        let mut finder = Finder::new(Options::default());
        finder.tree = true;
        finder.split = split;
        finder.nice = 24;
        let mut offered = 0;
        for at in 0..data.len() {
            let end = (at / 50 + 1) * 50;
            finder.index::<true>(&data[..end], at, at);
            for (d, n) in finder.candidates.all() {
                assert_eq!(n, length(&data[..end], at, d, (end - at).min(MAX_LEN)));
                offered += 1;
            }
        }
        assert!(offered > 10_000);
    }
}

// Links keep 32 bits of a position, so one exactly 4 GiB old looks like
// the current position. An edge can get that old, because a node takes over
// the edges of the equal suffix it replaces.
#[test]
fn a_tree_edge_4_gib_old_is_not_a_match() {
    let data = b"abcdefabcdeg";
    let base = 1 << 32;
    let mut finder = Finder::new(Options::default());
    finder.tree = true;
    for at in 0..6 {
        finder.index::<true>(data, at, base + at);
    }
    // Both edges of the first suffix lead to position 6.
    finder.children[0] = [7; 2];
    finder.index::<true>(data, 6, base + 6);
    assert_eq!(finder.candidates.all(), [(6, 5)]);
}
