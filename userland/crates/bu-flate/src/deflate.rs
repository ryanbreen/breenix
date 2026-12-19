use super::*;
use std::{cmp::Reverse, collections::BinaryHeap};

// RFC 1951 §4 suggests chained hashes and lazy matching. Our levels
// specify a chain budget, an early exit length, and the longest match
// for which we will look one byte ahead. Level 0 bypasses search.
const SEARCH: [(usize, usize, usize); 10] = [
    (0, 0, 0),
    (3, 16, 0),
    (24, 96, 12),
    (48, 128, 24),
    (80, 160, 32),
    (128, 192, 48),
    (192, 224, 64),
    (256, 258, 96),
    (512, 258, 128),
    (1024, 258, 257),
];

// Invert the RFC 1951 length table once. Distances have two codes per
// power of two after the four singletons, selected by the next highest bit.
const LENGTH_CODE: [u8; 259] = {
    let mut codes = [0; 259];
    let mut i = 1;
    while i < LENGTH.len() {
        let mut n = LENGTH[i];
        while n < 259 {
            codes[n] = i as u8;
            n += 1;
        }
        i += 1;
    }
    codes
};

fn distance_code(distance: usize) -> usize {
    let d = distance - 1;
    if d < 4 {
        return d;
    }
    let high = d.ilog2() as usize;
    2 * high + ((d >> (high - 1)) & 1)
}

#[inline]
fn common_prefix(target: &[u8], source: &[u8]) -> usize {
    let mut n = 0;
    while n + 8 <= target.len() {
        let a = u64::from_le_bytes(target[n..n + 8].try_into().unwrap());
        let b = u64::from_le_bytes(source[n..n + 8].try_into().unwrap());
        let diff = a ^ b;
        if diff != 0 {
            return n + (diff.trailing_zeros() / 8) as usize;
        }
        n += 8;
    }
    while n < target.len() && target[n] == source[n] {
        n += 1;
    }
    n
}

#[derive(Clone, Copy)]
enum Token {
    Byte(u8),
    Match { len: u16, dist: u16, li: u8, di: u8 },
}
struct Block {
    tokens: Vec<Token>,
    literals: [u32; 286],
    distances: [u32; 30],
}

#[derive(Default)]
struct Chains {
    heads: Vec<u32>,
    prev: Vec<u32>,
}

#[test]
fn chain_reaches_position_zero_at_the_window_limit() {
    let mut data = vec![0; WINDOW];
    data[..5].copy_from_slice(b"abcde");
    // The newer key differs by (1, -2, 1), so its base-257 hash
    // differs by exactly 65536. Search must follow its link back to 0.
    data[100..103].copy_from_slice(b"b`d");
    data.extend_from_slice(b"abcde");
    for level in [1, 6] {
        let block = Block::parse(&data, WINDOW, level, &mut Chains::default());
        assert!(matches!(
            block.tokens.as_slice(),
            [Token::Match {
                len: 5,
                dist: 32768,
                ..
            }]
        ));
    }
}

#[test]
fn lazy_probe_must_beat_the_current_match() {
    // The first match is "abcd". The probe at 'b' either ties it
    // or wins by one byte at the very end of the block.
    for (tail, wins) in [(b"abcde".as_slice(), false), (b"abcdef", true)] {
        let prefix = b"abcd!bcdef?";
        let data = [prefix.as_slice(), tail].concat();
        let block = Block::parse(&data, prefix.len(), 6, &mut Chains::default());
        if wins {
            assert!(matches!(
                block.tokens.as_slice(),
                [
                    Token::Byte(b'a'),
                    Token::Match {
                        len: 5,
                        dist: 7,
                        ..
                    }
                ]
            ));
        } else {
            assert!(matches!(
                block.tokens.as_slice(),
                [
                    Token::Match {
                        len: 4,
                        dist: 11,
                        ..
                    },
                    Token::Byte(b'e')
                ]
            ));
        }
    }
}

impl Block {
    fn parse(data: &[u8], start: usize, level: u8, chains: &mut Chains) -> Self {
        // Index one block plus the previous window. Each chain only
        // points backwards. An all-ones index terminates the chain.
        // Our base-257 hash uses one more than the byte alphabet size,
        // with 16 bucket bits to keep head storage at 256 KiB.
        let hash = |key: &[u8]| {
            ((usize::from(key[0]) * 257 + usize::from(key[1])) * 257 + usize::from(key[2])) & 65535
        };
        // Reset the bucket heads but reuse the link storage. The loop
        // overwrites prev[i] before a search can reach position i.
        let Chains { heads, prev } = chains;
        heads.clear();
        heads.resize(1 << 16, u32::MAX);
        prev.resize(data.len(), u32::MAX);
        // Slices hold their bounds in registers. Through the Vecs, a store
        // to a link can force the loop to load both headers again.
        let (heads, prev) = (&mut heads[..], &mut prev[..]);
        for (i, key) in data.windows(3).enumerate() {
            prev[i] = std::mem::replace(&mut heads[hash(key)], i as u32);
        }
        // The greedy level has no pending match or lookahead. Give its
        // short chain a constant bound in the token loop.
        if level == 1 {
            Self::tokens::<true>(data, start, prev, level)
        } else {
            Self::tokens::<false>(data, start, prev, level)
        }
    }

    fn tokens<const GREEDY: bool>(data: &[u8], start: usize, prev: &[u32], level: u8) -> Self {
        let (depth, nice, lazy) = SEARCH[if GREEDY { 1 } else { level as usize }];
        let best = |pos: usize, minimum: usize| {
            let max = 258.min(data.len() - pos);
            if max <= minimum {
                return (0, 0);
            }
            let target = &data[pos..pos + max];
            let mut len = minimum;
            let mut dist = 0;
            // A longer match must agree on both the last matching byte
            // and the next byte. Shift the slice only when the best
            // length changes, leaving the chain indices unchanged.
            let probe = |len: usize| {
                let bytes = &data[len - 1..];
                (bytes, *bytes[pos..].first_chunk::<2>().unwrap())
            };
            let (mut bytes, mut suffix) = probe(len);
            let mut candidate = prev[pos] as usize;
            let first = pos.saturating_sub(WINDOW);
            let mut remaining = depth;
            while candidate < pos && candidate >= first && remaining != 0 {
                remaining -= 1;
                if bytes[candidate..].first_chunk::<2>().unwrap() == &suffix {
                    let source = &data[candidate..candidate + max];
                    let n = common_prefix(target, source);
                    if n > len {
                        len = n;
                        dist = pos - candidate;
                        if len >= nice || len == max {
                            break;
                        }
                        (bytes, suffix) = probe(len);
                    }
                }
                candidate = prev[candidate] as usize;
            }
            // Our cost heuristic drops three-byte matches that need
            // more than ten distance extra bits (RFC 1951 §3.2.5).
            if dist == 0 || (len == 3 && dist > 4096) {
                (0, 0)
            } else {
                (len, dist)
            }
        };
        let mut b = Self {
            tokens: Vec::with_capacity(data.len() - start),
            literals: [0; 286],
            distances: [0; 30],
        };
        b.literals[256] = 1;
        let mut pos = start;
        let mut pending = None;
        while pos < data.len() {
            let (len, dist) = pending.take().unwrap_or_else(|| best(pos, 2));
            if len != 0 && len <= lazy {
                // A tie keeps this match, so search only for improvements.
                let next = best(pos + 1, len);
                if next.0 > len {
                    pending = Some(next)
                }
            }
            if len == 0 || pending.is_some() {
                let value = data[pos];
                b.tokens.push(Token::Byte(value));
                b.literals[value as usize] += 1;
                pos += 1;
            } else {
                let li = LENGTH_CODE[len] as usize;
                let di = distance_code(dist);
                b.literals[257 + li] += 1;
                b.distances[di] += 1;
                b.tokens.push(Token::Match {
                    len: len as u16,
                    dist: dist as u16,
                    li: li as u8,
                    di: di as u8,
                });
                pos += len;
            }
        }
        b
    }

    fn cost(&self, l: &[u8], d: &[u8]) -> usize {
        let mut sum = 0;
        for (i, &freq) in self.literals.iter().enumerate() {
            let extra = if i < 257 { 0 } else { EXTRA[i - 257] };
            sum += freq as usize * usize::from(l[i] + extra);
        }
        for (i, &freq) in self.distances.iter().enumerate() {
            sum += freq as usize * usize::from(d[i] + dist_extra(i));
        }
        sum
    }
    fn write(&self, w: &mut Bits, l: &[u8], d: &[u8]) -> io::Result<()> {
        let lit = canonical(l, false)?;
        let dst = canonical(d, false)?;
        for &token in &self.tokens {
            match token {
                Token::Byte(byte) => w.put(lit[byte as usize], l[byte as usize]),
                Token::Match { len, dist, li, di } => {
                    let i = li as usize;
                    let j = di as usize;
                    w.put(lit[i + 257], l[i + 257]);
                    w.put(len - LENGTH[i] as u16, EXTRA[i]);
                    w.put(dst[j], d[j]);
                    w.put(dist - DIST[j] as u16, dist_extra(j));
                }
            }
        }
        w.put(lit[256], l[256]);
        w.drain_bytes();
        Ok(())
    }
}

// Huffman, "A Method for the Construction of Minimum-Redundancy
// Codes" (1952). Rebalance over-deep trees by rounding nonzero weights
// up after division by two, until the RFC 1951 length bound holds.
// Break ties by symbol and creation order for reproducible output.
fn lengths(freq: &[u32], limit: u8) -> Vec<u8> {
    let mut weights = freq.to_vec();
    for i in 0..2 {
        if weights.iter().filter(|&&w| w != 0).count() < 2 {
            weights[i] = weights[i].max(1)
        }
    }
    loop {
        let mut heap = BinaryHeap::new();
        for (i, &w) in weights.iter().enumerate() {
            if w != 0 {
                heap.push(Reverse((w, i)))
            }
        }
        let mut parent = vec![0; weights.len()];
        while heap.len() > 1 {
            let Reverse((a, i)) = heap.pop().unwrap();
            let Reverse((b, j)) = heap.pop().unwrap();
            parent[i] = parent.len();
            parent[j] = parent.len();
            heap.push(Reverse((a + b, parent.len())));
            parent.push(0);
        }
        let mut depths = vec![0; parent.len()];
        for i in (0..parent.len()).rev() {
            if parent[i] != 0 {
                depths[i] = depths[parent[i]] + 1
            }
        }
        depths.truncate(weights.len());
        if depths.iter().all(|&n| n <= limit) {
            return depths;
        }
        for w in &mut weights {
            *w = w.div_ceil(2)
        }
    }
}

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    pending: u64,
    count: u8,
}
impl Bits {
    // At most 31 pending bits and 16 new bits fit in one word.
    #[inline]
    fn put(&mut self, value: u16, len: u8) {
        self.pending |= u64::from(value) << self.count;
        self.count += len;
        if self.count >= 32 {
            self.bytes
                .extend_from_slice(&(self.pending as u32).to_le_bytes());
            self.pending >>= 32;
            self.count -= 32;
        }
    }
    fn drain_bytes(&mut self) {
        while self.count >= 8 {
            self.bytes.push(self.pending as u8);
            self.pending >>= 8;
            self.count -= 8;
        }
    }
    fn align(&mut self) {
        self.drain_bytes();
        self.put(0, (8 - self.count) % 8);
        self.drain_bytes();
    }
    fn size(&self) -> usize {
        self.bytes.len() * 8 + self.count as usize
    }
}

// RFC 1951 §3.2.7. Runs may cross the alphabet boundary.
fn dynamic_header(w: &mut Bits, l: &[u8], d: &[u8]) -> io::Result<()> {
    let nl = l.iter().rposition(|&x| x != 0).unwrap() + 1;
    let nd = d.iter().rposition(|&x| x != 0).unwrap() + 1;
    let values = [&l[..nl], &d[..nd]].concat();
    let mut runs = Vec::new();
    let mut freqs = [0; 19];
    let mut pos = 0;
    while pos < values.len() {
        let v = values[pos];
        let n = values[pos..].iter().take_while(|&&b| b == v).count();
        let (symbol, len, base, extra) = if v == 0 && n >= 11 {
            (18, n.min(138), 11, 7)
        } else if v == 0 && n >= 3 {
            (17, n.min(10), 3, 3)
        } else if pos > 0 && v == values[pos - 1] && n >= 3 {
            (16, n.min(6), 3, 2)
        } else {
            (v as usize, 1, 1, 0)
        };
        runs.push((symbol, (len - base) as u16, extra));
        freqs[symbol] += 1;
        pos += len;
    }
    let cl = lengths(&freqs, 7);
    let codes = canonical(&cl, true)?;
    let nc = (ORDER.iter().rposition(|&i| cl[i] != 0).unwrap() + 1).max(4);
    w.put((nl - 257) as u16, 5);
    w.put((nd - 1) as u16, 5);
    w.put((nc - 4) as u16, 4);
    for &i in &ORDER[..nc] {
        w.put(u16::from(cl[i]), 3)
    }
    for (symbol, value, n) in runs {
        w.put(codes[symbol], cl[symbol]);
        w.put(value, n);
    }
    Ok(())
}

// GNU gzip manual, --rsyncable. Our boundary policy selects the
// strongest fingerprint in a 4 to 16 KiB range. Shifting one bit per
// byte forgets the prefix after 32 bytes. An insertion before the range
// then usually selects the same byte. The multiplier is the fractional
// golden ratio scaled to a u32 (multiplicative hashing).
fn restart(data: &[u8]) -> usize {
    let mut hash = 0u32;
    let mut best = 0;
    let mut end = data.len();
    for (i, &byte) in data.iter().take(16 * 1024).enumerate() {
        hash = (hash << 1).wrapping_add(u32::from(byte).wrapping_mul(0x9e3779b9));
        if i + 1 >= 4 * 1024 && hash > best {
            best = hash;
            end = i + 1;
        }
    }
    end
}

pub(super) fn deflate(
    input: &mut impl Read,
    out: &mut impl Write,
    level: u8,
    format: Format,
    stats: &mut Stats,
    rsyncable: bool,
) -> io::Result<()> {
    // One full stored block (§3.2.4), one byte of lookahead for BFINAL,
    // and at most one preceding window. No dependence on read boundaries.
    const BLOCK: usize = 65535;
    let mut data = Vec::with_capacity(WINDOW + BLOCK + 1);
    let mut start = 0;
    let mut bits = Bits::default();
    let mut chains = Chains::default();
    loop {
        let target = start + BLOCK + 1;
        input
            .take((target - data.len()) as u64)
            .read_to_end(&mut data)?;
        let end = if rsyncable {
            restart(&data[..data.len().min(BLOCK)])
        } else {
            data.len().min(start + BLOCK)
        };
        let last = end == data.len();
        let bytes = &data[start..end];
        stats.update(format, bytes);
        bits.put(u16::from(last), 1);
        let mut stored = true;
        if level != 0 {
            let block = Block::parse(&data[..end], start, level, &mut chains);
            let fixed = block.cost(&FIXED, &[5; 32]);
            let lit = lengths(&block.literals, 15);
            let dist = lengths(&block.distances, 15);
            let mut header = Bits::default();
            dynamic_header(&mut header, &lit, &dist)?;
            header.drain_bytes();
            let dynamic = header.size() + block.cost(&lit, &dist);
            if fixed.min(dynamic) < (bytes.len() + 4) * 8 {
                stored = false;
                if fixed <= dynamic {
                    bits.put(1, 2);
                    block.write(&mut bits, &FIXED, &[5; 32])?;
                } else {
                    bits.put(2, 2);
                    for b in header.bytes {
                        bits.put(u16::from(b), 8)
                    }
                    bits.put(header.pending as u16, header.count);
                    block.write(&mut bits, &lit, &dist)?;
                }
            }
        }
        if stored {
            bits.put(0, 2);
            bits.align();
            let len = bytes.len() as u16;
            bits.put(len, 16);
            bits.put(!len, 16);
            bits.bytes.extend_from_slice(bytes);
        }
        if rsyncable && !last && bits.count != 0 {
            // RFC 1951 §3.2.4. An empty stored block ends on a byte
            // boundary without padding the preceding Huffman block.
            bits.put(0, 3);
            bits.align();
            bits.put(0, 16);
            bits.put(u16::MAX, 16);
        }
        if last {
            bits.align()
        }
        out.write_all(&bits.bytes)?;
        if last {
            return Ok(());
        }
        bits.bytes.clear();
        start = if rsyncable { 0 } else { WINDOW };
        data.drain(..end - start);
    }
}
