//! Find repeats in a sliding window and describe them as RFC 8878 sequences.
//!
//! Each position is filed under a hash of its first bytes. A chain links the
//! positions with the same hash, newest first, and a search follows it for a
//! limited number of steps. Lazy strategies look one or two bytes ahead for a
//! better match before they settle.
use crate::params::{Long, Params};

/// Literal bytes and the sequences that place them. A sequence is a literal
/// length, an offset value (section 3.1.1.5: 1 to 3 name a recent offset),
/// and a match length.
#[derive(Default)]
pub struct Sequences {
    pub literals: Vec<u8>,
    pub list: Vec<[usize; 3]>,
}

#[derive(Clone, Copy)]
struct Found {
    len: usize,
    dist: usize,
    gain: i64,
}

const MIX: u64 = 0x9e37_79b9_7f4a_7c15;

struct Rolling {
    p: Long,
    table: Vec<u32>,
    hash: u64,
    /// The multiplier's power that removes the oldest byte.
    oldest: u64,
    /// The bytes read into the hash end here.
    fed: usize,
    /// The hash started afresh here.
    base: usize,
    found: Vec<(usize, usize, usize)>,
}

impl Rolling {
    fn new(p: Long) -> Self {
        Self {
            p,
            table: vec![0; 1 << p.hash],
            hash: 0,
            oldest: (0..p.min_match).fold(1u64, |n, _| n.wrapping_mul(MIX)),
            fed: 0,
            base: 0,
            found: Vec::new(),
        }
    }

    /// Hash every position up to `end`, and keep the matches that start at or
    /// after `start`.
    fn feed(&mut self, buf: &[u8], low: usize, start: usize, reach: usize) {
        self.found.clear();
        let width = self.p.min_match as usize;
        let slots = 1usize << self.p.bucket;
        if self.fed < low {
            self.hash = 0;
            self.fed = low;
            self.base = low;
        }
        for i in self.fed..buf.len() {
            self.hash = self
                .hash
                .wrapping_mul(MIX)
                .wrapping_add(u64::from(buf[i]) + 1);
            if i >= self.base + width {
                self.hash = self
                    .hash
                    .wrapping_sub(self.oldest.wrapping_mul(u64::from(buf[i - width]) + 1));
            }
            if i + 1 < self.base + width {
                continue;
            }
            let key = (self.hash ^ (self.hash >> 29)).wrapping_mul(MIX);
            if key & ((1 << self.p.rate) - 1) != 0 {
                continue;
            }
            let at = i + 1 - width;
            let row = (key >> (64 - self.p.hash)) as usize & !(slots - 1);
            let mut best = (0, 0);
            if at >= start {
                for &entry in &self.table[row..row + slots] {
                    let Some(old) = (entry as usize).checked_sub(1) else {
                        continue;
                    };
                    if old < low || old >= at || at - old > reach {
                        continue;
                    }
                    let len = common(buf, old, at);
                    if len >= width && len > best.0 {
                        best = (len, at - old);
                    }
                }
            }
            if best.0 != 0 && self.found.last().is_none_or(|m| m.0 + m.1 < at + best.0) {
                self.found.push((at, best.0, best.1));
            }
            self.table.copy_within(row..row + slots - 1, row + 1);
            self.table[row] = at as u32 + 1;
        }
        self.fed = buf.len();
    }
}

/// The length of the match between two positions, up to the end of `buf`.
fn common(buf: &[u8], old: usize, at: usize) -> usize {
    let (a, b) = (&buf[old..], &buf[at..]);
    let mut n = 0;
    while let (Some(x), Some(y)) = (word(a, n), word(b, n)) {
        if x != y {
            return n + (x ^ y).trailing_zeros() as usize / 8;
        }
        n += 8;
    }
    while n < b.len() && a[n] == b[n] {
        n += 1;
    }
    n
}

fn word(b: &[u8], at: usize) -> Option<u64> {
    let bytes = b.get(at..at + 8)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

pub struct Matcher {
    p: Params,
    /// History, then the current block.
    buf: Vec<u8>,
    /// Nothing before this index may be used.
    low: usize,
    /// Bytes of a dictionary at the front of `buf`.
    dict: usize,
    window: usize,
    next: usize,
    head: Vec<u32>,
    chain: Vec<u32>,
    long: Option<Rolling>,
    /// The recent offsets. Zero is one this matcher does not know.
    pub recent: [usize; 3],
}

impl Matcher {
    /// `history` precedes the data. A dictionary can be used until the frame
    /// passes the window size; other history only within the window.
    pub fn new(p: Params, long: Option<Long>, window: usize, history: &[u8], dict: bool) -> Self {
        Self {
            p,
            buf: history.to_vec(),
            low: 0,
            dict: if dict { history.len() } else { 0 },
            window,
            next: 0,
            head: vec![0; 1 << p.hash],
            chain: vec![0; 1 << p.chain],
            long: long.map(Rolling::new),
            recent: if dict { [1, 4, 8] } else { [0; 3] },
        }
    }

    /// Change the search, keeping the most recent history.
    pub fn retune(&mut self, p: Params) {
        self.p = p;
        self.head = vec![0; 1 << p.hash];
        self.chain = vec![0; 1 << p.chain];
        self.next = self.buf.len().saturating_sub(1 << 20).max(self.low);
    }

    fn slide(&mut self) {
        let keep = self.window;
        if self.low == 0 && self.dict != 0 || self.buf.len() <= keep + keep.min(1 << 30) + (1 << 20)
        {
            return;
        }
        let cut = self.buf.len() - keep;
        self.buf.drain(..cut);
        self.low = self.low.saturating_sub(cut);
        self.dict = 0;
        self.next = self.next.saturating_sub(cut);
        let shift = |v: &mut u32| *v = v.saturating_sub(cut as u32);
        self.head.iter_mut().for_each(shift);
        // The chain is indexed by position, so its rows move too.
        let mask = self.chain.len() - 1;
        self.chain.rotate_left(cut & mask);
        self.chain.iter_mut().for_each(shift);
        if let Some(long) = &mut self.long {
            long.fed = long.fed.saturating_sub(cut);
            long.base = long.base.saturating_sub(cut);
            long.table.iter_mut().for_each(shift);
        }
    }

    fn hash(&self, at: usize) -> Option<usize> {
        let v = word(&self.buf, at)?;
        let v = v << (64 - 8 * self.p.min_match);
        Some((v.wrapping_mul(MIX) >> (64 - self.p.hash)) as usize)
    }

    fn insert_to(&mut self, end: usize) {
        let mask = self.chain.len() - 1;
        while self.next < end {
            let Some(h) = self.hash(self.next) else {
                return;
            };
            self.chain[self.next & mask] = self.head[h];
            self.head[h] = self.next as u32 + 1;
            self.next += 1;
        }
    }

    fn find(&mut self, at: usize, run: usize, reach: usize, cursor: &mut usize) -> Option<Found> {
        self.insert_to(at);
        let mut best = Found {
            len: 2,
            dist: 0,
            gain: 0,
        };
        // An estimate of the bits saved over sending literals.
        let mut offer = |len: usize, dist: usize, cost: u32| {
            let gain = 6 * len as i64 - i64::from(cost) - 8;
            if len >= 3 && gain > best.gain {
                best = Found { len, dist, gain };
            }
        };
        let [a, b, c] = self.recent;
        let known = if run == 0 {
            [b, c, a.saturating_sub(1)]
        } else {
            [a, b, c]
        };
        for dist in known {
            if dist != 0 && dist <= reach && dist <= at - self.low {
                offer(common(&self.buf, at - dist, at), dist, 1);
            }
        }
        if let Some(long) = &self.long {
            while long.found.get(*cursor).is_some_and(|m| m.0 + m.1 <= at) {
                *cursor += 1;
            }
            if let Some(&(start, len, dist)) = long.found.get(*cursor) {
                if start <= at && dist <= at - self.low {
                    offer(start + len - at, dist, (dist + 3).ilog2());
                }
            }
        }
        let enough = if self.p.strategy >= 7 {
            (self.p.target as usize).max(32)
        } else {
            256
        };
        if let Some(h) = self.hash(at) {
            let mask = self.chain.len() - 1;
            let mut entry = self.head[h];
            let mut longest = 0;
            for _ in 0..1u32 << self.p.search.min(16) {
                let Some(old) = (entry as usize).checked_sub(1) else {
                    break;
                };
                if old < self.low || old >= at || at - old > reach {
                    break;
                }
                // A longer match must agree at the byte that ended the last.
                if self.buf.get(at + longest) == self.buf.get(old + longest) {
                    let len = common(&self.buf, old, at);
                    if len > longest {
                        longest = len;
                        offer(len, at - old, (at - old + 3).ilog2());
                        if len >= enough || at + len == self.buf.len() {
                            break;
                        }
                    }
                }
                if at - old > mask {
                    break;
                }
                let older = self.chain[old & mask];
                if older >= entry {
                    break;
                }
                entry = older;
            }
        }
        (best.dist != 0).then_some(best)
    }

    /// The offset value that names `dist` after `run` literals, and the
    /// change it makes to the recent offsets.
    fn name(&mut self, dist: usize, run: usize) -> usize {
        let shift = usize::from(run == 0);
        for id in shift..3 {
            if self.recent[id] == dist {
                self.recent[..=id].rotate_right(1);
                return id + 1 - shift;
            }
        }
        let value = if run == 0 && self.recent[0] > 1 && self.recent[0] - 1 == dist {
            3
        } else {
            dist + 3
        };
        self.recent.rotate_right(1);
        self.recent[0] = dist;
        value
    }

    /// Add one block to the history and describe it.
    pub fn block(&mut self, data: &[u8]) -> Sequences {
        self.slide();
        let start = self.buf.len();
        self.buf.extend_from_slice(data);
        let end = self.buf.len();
        // Once the frame is larger than the window the dictionary is gone.
        let mut reach = self.window;
        if self.dict != 0 && self.low == 0 {
            if end - self.dict <= self.window {
                reach = usize::MAX;
            } else {
                self.low = self.dict;
            }
        }
        if let Some(long) = &mut self.long {
            long.feed(&self.buf, self.low, start, reach);
        }
        let depth = match self.p.strategy {
            ..=3 => 0,
            4 => 1,
            _ => 2,
        };
        let step = if self.p.strategy == 1 {
            1 + self.p.target as usize
        } else {
            1
        };
        let mut out = Sequences::default();
        let mut cursor = 0;
        let (mut at, mut anchor) = (start, start);
        while at + 3 <= end {
            let Some(mut m) = self.find(at, at - anchor, reach, &mut cursor) else {
                // Skip faster through data without repeats.
                self.insert_to(at + 1);
                at += step + if depth == 0 { (at - anchor) >> 8 } else { 0 };
                if depth == 0 {
                    self.next = self.next.max(at);
                }
                continue;
            };
            let mut ahead = 1;
            while ahead <= depth && at + ahead + 3 <= end {
                let mut view = cursor;
                let better = self
                    .find(at + ahead, at + ahead - anchor, reach, &mut view)
                    .filter(|n| n.gain > m.gain + 6 * ahead as i64);
                if let Some(n) = better {
                    at += ahead;
                    m = n;
                    cursor = view;
                    ahead = 1;
                } else {
                    ahead += 1;
                }
            }
            while at > anchor
                && at - m.dist > self.low
                && self.buf[at - 1] == self.buf[at - 1 - m.dist]
            {
                at -= 1;
                m.len += 1;
            }
            let run = at - anchor;
            let value = self.name(m.dist, run);
            out.literals.extend_from_slice(&self.buf[anchor..at]);
            out.list.push([run, value, m.len]);
            self.insert_to(at + 1);
            at += m.len;
            anchor = at;
            if self.p.strategy <= 2 {
                self.next = self.next.max(at.saturating_sub(2));
            }
        }
        out.literals.extend_from_slice(&self.buf[anchor..end]);
        out
    }
}
