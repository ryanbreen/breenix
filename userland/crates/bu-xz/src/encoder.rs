//! Inverse of Pavlov's range decoder. The interval's low endpoint has
//! an extra carry bit. Delay publishing a byte while a carry could
//! propagate through the following run of FF bytes.
use super::{container::*, model::*, *};
use io::{BufReader, Result};

struct Range {
    low: u64,
    range: u32,
    pending: u8,
    run: usize,
    bytes: Vec<u8>,
}
impl Range {
    fn new() -> Self {
        Self {
            low: 0,
            range: u32::MAX,
            pending: 0,
            run: 0,
            bytes: Vec::new(),
        }
    }
    fn shift(&mut self) {
        let carry = (self.low >> 32) as u8;
        let next = (self.low >> 24) as u8;
        if next != 255 || carry != 0 {
            self.bytes.push(self.pending.wrapping_add(carry));
            self.bytes
                .extend(std::iter::repeat_n(255u8.wrapping_add(carry), self.run));
            self.run = 0;
            self.pending = next;
        } else {
            self.run += 1
        }
        self.low = ((self.low as u32) << 8) as u64;
    }
    fn finish(&mut self) {
        for _ in 0..5 {
            self.shift()
        }
    }
}
impl Bits for Range {
    #[inline(always)]
    fn split(&mut self, p: Option<u16>, bit: usize) -> Result<usize> {
        let bound = p.map_or(self.range >> 1, |prob| (self.range >> 11) * prob as u32);
        if bit == 1 {
            self.low += bound as u64
        }
        self.range = if bit == 0 || p.is_none() {
            bound
        } else {
            self.range - bound
        };
        if self.range < TOP {
            self.range <<= 8;
            self.shift()
        }
        Ok(bit)
    }
}

// Linear interpolation between powers of two approximates -log2(p).
// Prices use 64 units per bit. Trial symbols leave the model untouched.
const PRICES: [u32; TOTAL as usize] = {
    let mut table = [0; TOTAL as usize];
    let mut mass = 1u32;
    while mass < TOTAL {
        let log = mass.ilog2();
        table[mass as usize] = (12 - log) * 64 - ((mass << 6) >> log);
        mass += 1;
    }
    table
};
// Repeated squaring of a normalized Q31 mantissa gives one fractional
// log bit per step. Round to the nearest 1/64 bit after the seventh.
const LOG_PRICES: [u32; TOTAL as usize] = {
    let mut table = [0; TOTAL as usize];
    let mut mass = 1u32;
    while mass < TOTAL {
        let log = mass.ilog2();
        let mut x = (mass as u64) << (31 - log);
        let mut fraction = 0;
        let mut i = 0;
        while i < 7 {
            x = (x * x) >> 31;
            let bit = x >> 32;
            x >>= bit;
            fraction = fraction * 2 + bit as u32;
            i += 1;
        }
        table[mass as usize] = (11 - log) * 64 - ((fraction + 1) >> 1);
        mass += 1;
    }
    table
};
struct Price<const LOG: bool = false>(u32);
impl<const LOG: bool> Bits for Price<LOG> {
    const UPDATE: bool = false;
    #[inline(always)]
    fn split(&mut self, p: Option<u16>, bit: usize) -> Result<usize> {
        let prob = u32::from(p.unwrap_or((TOTAL / 2) as u16));
        let mass = if bit == 0 { prob } else { TOTAL - prob };
        self.0 += if LOG {
            LOG_PRICES[mass as usize]
        } else {
            PRICES[mass as usize]
        };
        Ok(bit)
    }
    #[inline(always)]
    fn direct(&mut self, width: usize, d: usize) -> Result<usize> {
        self.0 += (width as u32 - 4) * 64;
        Ok(d & ((1 << width) - 16))
    }
    // The symbol is already known. Each prefix indexes one probability,
    // so pricing a bit need not wait for the preceding tree step.
    #[inline(always)]
    fn tree(&mut self, t: &mut [u16], width: usize, reverse: bool, v: usize) -> Result<usize> {
        let top = 1 << width;
        let value = v & (top - 1);
        let path = top
            | if reverse {
                v.reverse_bits() >> (usize::BITS as usize - width)
            } else {
                value
            };
        for shift in (0..width).rev() {
            let prefix = path >> shift;
            self.split(Some(t[prefix >> 1]), prefix & 1)?;
        }
        Ok(value)
    }
}

#[derive(Clone, Copy, Default)]
struct Heads {
    pair: usize,
    root: usize,
    #[cfg(target_arch = "aarch64")]
    short: [u32; 2],
}

#[cfg(target_arch = "aarch64")]
const PREFIXES: usize = 1 << 19;
// The additional prefix lookups and resumed matches slowed binary
// compression on x86-64. Keep the scalar triple tree outside ARM64.
const SPLIT_TREE: bool = cfg!(target_arch = "aarch64");

// Direct short matches and a chain or tree of suffixes. Links are relative,
// so the window can slide without revisiting any entry in the hash table.
struct Finder {
    pairs: Vec<usize>,
    heads: Vec<usize>,
    split: bool,
    #[cfg(target_arch = "aarch64")]
    prefixes: Vec<u32>,
    links: Vec<u32>,
    dict: usize,
    depth: usize,
    nice: usize,
    width: usize,
    tree: bool,
    automatic_tree: bool,
    children: Vec<[u32; 2]>,
    candidates: Vec<(usize, usize)>,
    horizon: usize,
}
impl Finder {
    fn new(o: Options) -> Self {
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
            candidates: vec![],
            horizon: if o.search.fast.unwrap_or(depth < 32) {
                32
            } else {
                256
            },
            pairs: vec![0; 65536],
            heads: vec![0; (o.dict() / 8).clamp(1 << 15, 1 << 20)],
            split: k == 6 && !o.extreme && o.search.finder.is_none() && o.search.dict == 0,
            #[cfg(target_arch = "aarch64")]
            prefixes: vec![],
            links: vec![],
            dict: o.dict(),
            depth,
            nice,
        }
    }
    fn hash(&self, word: u32) -> usize {
        // Multiplicative hash, using the golden ratio fraction.
        (word.wrapping_mul(0x9e3779b9) >> (32 - self.heads.len().ilog2())) as usize
    }
    #[cfg(target_arch = "aarch64")]
    fn prefix(word: u32) -> usize {
        (word.wrapping_mul(0x9e3779b9) >> (32 - PREFIXES.ilog2())) as usize
    }
    fn long_hash(&self, word: u32, fifth: u8) -> usize {
        self.hash(word ^ (u32::from(fifth) * 0x01010101))
    }
    // Look for structure before paying for a trial parse of a full stored
    // packet. A uniform byte distribution alone misses duplicated noise.
    // Check both literal contexts and four-byte repetitions, including
    // matches against previously stored packets in the dictionary.
    fn incompressible(&self, data: &[u8], start: usize, base: usize) -> bool {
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
                let h = if SPLIT_TREE && self.split && j + 1 < bytes.len() {
                    self.long_hash(word, bytes[j + 1])
                } else {
                    self.hash(word & 0xffffff)
                };
                let d = base + at + 1 - self.heads[h];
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
    #[cfg_attr(target_arch = "aarch64", inline(always))]
    fn insert<const STORED: bool>(&mut self, s: &[u8], pos: usize) -> Heads {
        let mut pair = 0;
        let mut prev = 0;
        #[cfg(target_arch = "aarch64")]
        let mut short = [0; 2];
        if s.len() >= 2 {
            let key = u16::from_le_bytes([s[0], s[1]]) as usize;
            pair = std::mem::replace(&mut self.pairs[key], pos + 1);
            if SPLIT_TREE && self.tree && self.split {
                #[cfg(target_arch = "aarch64")]
                {
                    if !STORED && self.prefixes.is_empty() {
                        self.prefixes.resize(2 * PREFIXES, 0);
                    }
                    // Only hints use truncated positions. Check both the distance
                    // and the actual bytes before offering a short match.
                    let now = (pos + 1) as u32;
                    if !STORED && s.len() >= 3 {
                        let triple = key as u32 | (u32::from(s[2]) << 16);
                        let h = Self::prefix(triple);
                        short[0] = now.wrapping_sub(std::mem::replace(&mut self.prefixes[h], now));
                    }
                    if s.len() >= 4 {
                        let word = u32::from_le_bytes(s[..4].try_into().unwrap());
                        if !STORED {
                            let h = PREFIXES + Self::prefix(word);
                            short[1] =
                                now.wrapping_sub(std::mem::replace(&mut self.prefixes[h], now));
                        }
                        if s.len() >= 5 {
                            let h = self.long_hash(word, s[4]);
                            prev = std::mem::replace(&mut self.heads[h], pos + 1);
                        }
                    }
                }
            } else if s.len() >= self.width {
                let word = match self.width {
                    2 => key as u32,
                    3 => key as u32 | (u32::from(s[2]) << 16),
                    _ => u32::from_le_bytes(s[..4].try_into().unwrap()),
                };
                let h = self.hash(word);
                prev = std::mem::replace(&mut self.heads[h], pos + 1);
            }
        }
        let link = (pos + 1 - prev).min(self.dict + 1) as u32;
        if !self.tree {
            if self.links.len() < self.dict {
                self.links.push(link)
            } else {
                self.links[pos % self.dict] = link
            }
        }
        Heads {
            pair: pos + 1 - pair,
            root: link as usize,
            #[cfg(target_arch = "aarch64")]
            short,
        }
    }
    // Insert the suffix as a new binary tree root. Partition the old
    // tree along the search path, keeping only in-window children.
    fn index<const COLLECT: bool>(&mut self, data: &[u8], at: usize, pos: usize) -> (usize, usize) {
        let head = self.insert::<false>(&data[at..], pos);
        self.walk::<COLLECT>(data, at, pos, head)
    }
    #[cfg_attr(not(target_arch = "aarch64"), inline(always))]
    fn walk<const COLLECT: bool>(
        &mut self,
        data: &[u8],
        at: usize,
        pos: usize,
        Heads {
            pair,
            root: mut d,
            #[cfg(target_arch = "aarch64")]
            short,
        }: Heads,
    ) -> (usize, usize) {
        if !self.tree {
            return (pair, d);
        }
        self.candidates.clear();
        // Skipped positions must maintain the same tree, but no parser
        // consumes their candidates or needs matches beyond the key.
        let limit = if COLLECT { MAX_LEN } else { self.nice }.min(data.len() - at);
        let mut best = 2;
        #[cfg(target_arch = "aarch64")]
        if COLLECT && !self.prefixes.is_empty() {
            // The root will be compared below. Price each distance only
            // once when several prefix lengths found the same suffix.
            for dist in short.map(|v| v as usize) {
                if dist != 0 && dist <= self.dict && (dist != d || d == self.dict) {
                    let n = length(data, at, dist, limit);
                    if n > best {
                        self.candidates.push((dist, n));
                        best = n;
                    }
                }
            }
        }
        if self.children.len() <= pos && self.children.len() < self.dict {
            self.children.push([0; 2]);
        }
        let root = if self.dict.is_power_of_two() {
            pos & (self.dict - 1)
        } else {
            pos % self.dict
        };
        let links = self.children.as_flattened_mut();
        let mut holes = [(2 * root, 0), (2 * root + 1, 0)];
        let len = self.nice.min(limit);
        for _ in 0..self.depth {
            if d > at || d >= self.dict {
                break;
            }
            let old = if d <= root {
                root - d
            } else {
                root + self.dict - d
            };
            // Fetch both edges while the ordering of the suffixes is
            // still unknown. The current node is older than both holes.
            let edges = &links[2 * old..][..2];
            let (left, right) = (edges[0], edges[1]);
            let (n, greater) = compare(data, at, d, limit);
            if COLLECT && n > best {
                self.candidates.push((d, n));
                best = n;
            }
            if n >= len {
                // Replace an equal key, retaining both of its neighbours.
                // Links are distances from the parent that owns the edge.
                for ((edge, back), child) in holes.into_iter().zip([left, right]) {
                    let distance = d - back + child as usize;
                    links[edge] = if child != 0 && distance < self.dict {
                        distance as u32
                    } else {
                        0
                    };
                }
                return (pair, d);
            }
            let side = usize::from(greater);
            let (edge, back) = holes[side];
            links[edge] = (d - back) as u32;
            holes[side] = (2 * old + (1 - side), d);
            let next = if greater { left } else { right };
            if next == 0 {
                break;
            }
            d += next as usize;
        }
        for (edge, _) in holes {
            links[edge] = 0
        }
        (pair, d)
    }
}

#[derive(Clone, Copy)]
struct Path {
    cost: u32,
    // Length of a repeat after one literal. The token is either that
    // literal or a match immediately before it.
    resumed: u16,
    state: State,
    token: Token,
}
impl Path {
    fn offer<const LOG: bool>(
        &self,
        model: &mut Model,
        data: &[u8],
        pos: usize,
        steps: &mut [Path],
        t: Token,
    ) -> Result<()> {
        let to = &mut steps[t.len()];
        if to.cost <= self.cost {
            return Ok(());
        }
        let mut price = Price::<LOG>(self.cost);
        symbol(model, &mut price, self.state, data, pos, t)?;
        self.relax(to, t, price.0);
        Ok(())
    }
    #[inline(always)]
    fn relax(&self, to: &mut Path, t: Token, cost: u32) {
        if cost < to.cost {
            *to = Path {
                cost,
                resumed: 0,
                state: self.state,
                token: t,
            };
            to.state.advance(t)
        }
    }
    // A cheaper prefix can evict a useful distance. Price the complete
    // sequence before discarding the state at the first mismatch.
    #[inline(always)]
    fn resume(
        &self,
        model: &mut Model,
        data: &[u8],
        at: usize,
        steps: &mut [Path],
        first: Token,
    ) -> Result<()> {
        let (n, d) = match first {
            Token::Match(d, n) => (n, d),
            Token::Rep(k, n) => (n, self.state.reps[k]),
            Token::Literal(_) => (0, self.state.reps[0]),
            Token::End => unreachable!(),
        };
        if n + 3 >= steps.len() {
            return Ok(());
        }
        let p = at + n + 1;
        if data[p..p + 2] != data[p - d..p - d + 2] {
            return Ok(());
        }
        let m = length(data, p, d, steps.len() - n - 2);
        let to = &mut steps[n + 1 + m];
        if to.cost <= self.cost {
            return Ok(());
        }
        let mut state = self.state;
        let mut price = Price::<true>(self.cost);
        let sequence = [
            (at, first),
            (p - 1, Token::Literal(data[p - 1])),
            (p, Token::Rep(0, m)),
        ];
        for &(pos, token) in &sequence[usize::from(n == 0)..] {
            symbol(model, &mut price, state, data, pos, token)?;
            if price.0 >= to.cost {
                return Ok(());
            }
            state.advance(token);
        }
        *to = Path {
            cost: price.0,
            state,
            token: first,
            resumed: m as u16,
        };
        Ok(())
    }

    // Only the slot tree and length vary across a normal match run.
    // Price the other distance bits once, even for the short lengths.
    fn runs<const LOG: bool>(
        &self,
        model: &mut Model,
        slots: &mut [[u32; 64]; 4],
        pos: usize,
        steps: &mut [Path],
        first: usize,
        token: Token,
    ) -> Result<()> {
        if let Token::Match(d, last) = token {
            let targets = &mut steps[first..=last];
            if targets.iter().all(|to| to.cost <= self.cost) {
                return Ok(());
            }
            let slot = Model::slot(d - 1);
            let mut common = Price::<LOG>(self.cost);
            model.match_prefix(&mut common, self.state.kind, pos)?;
            model.distance_tail(&mut common, slot, d - 1)?;
            for (n, to) in (first..).zip(targets) {
                if to.cost <= common.0 {
                    continue;
                }
                let group = (n - 2).min(3);
                let cost = &mut slots[group][slot];
                if *cost == 0 {
                    let mut price = Price::<LOG>(0);
                    model.slot_bits(&mut price, group, slot)?;
                    *cost = price.0;
                }
                let mut price = Price::<LOG>(common.0 + *cost);
                if to.cost > price.0 {
                    model.length(&mut price, pos, false, n)?;
                    self.relax(to, Token::Match(d, n), price.0);
                }
            }
            return Ok(());
        }
        let Token::Rep(k, _) = token else {
            unreachable!()
        };
        let mut fixed = None;
        for (n, to) in steps[..=token.len()].iter_mut().enumerate().skip(first) {
            if to.cost <= self.cost {
                continue;
            }
            let t = Token::Rep(k, n);
            let mut price = Price::<LOG>(self.cost);
            if let Some(base) = fixed {
                // A length can only increase this fixed cost.
                if to.cost <= base {
                    continue;
                }
                price.0 = base;
                model.length(&mut price, pos, true, n)?;
            } else {
                // No literal context is read on a match.
                model.token(&mut price, self.state, pos, 0, 0, t)?;
                if n >= 2 && n < token.len() {
                    let mut length = Price::<LOG>(0);
                    model.length(&mut length, pos, true, n)?;
                    fixed = Some(price.0 - length.0);
                }
            }
            self.relax(to, t, price.0);
        }
        Ok(())
    }
}
fn symbol(
    model: &mut Model,
    bits: &mut impl Bits,
    state: State,
    data: &[u8],
    pos: usize,
    t: Token,
) -> Result<()> {
    let prev = if pos == 0 { 0 } else { data[pos - 1] };
    let predict = if state.kind >= 7 {
        data[pos - state.reps[0]]
    } else {
        0
    };
    model.token(bits, state, pos, prev, predict, t)?;
    Ok(())
}
#[inline(always)]
fn length(data: &[u8], p: usize, d: usize, limit: usize) -> usize {
    if d > p {
        return 0;
    }
    compare(data, p, d, limit).0
}

// Big-endian words sort like byte strings. The first unequal word
// gives both the common prefix length and the side of the older key.
#[inline(always)]
fn compare(data: &[u8], p: usize, d: usize, limit: usize) -> (usize, bool) {
    let a = &data[p..p + limit];
    let b = &data[p - d..p - d + limit];
    let mut n = 0;
    while n + 8 <= limit {
        let x = u64::from_be_bytes(a[n..n + 8].try_into().unwrap());
        let y = u64::from_be_bytes(b[n..n + 8].try_into().unwrap());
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

struct Parser {
    finder: Finder,
    model: Model,
    state: State,
    paths: Vec<Path>,
    tokens: Vec<Token>,
}
impl Parser {
    fn new(o: Options) -> Result<Self> {
        Ok(Self {
            finder: Finder::new(o),
            model: Model::new(o.prop, true)?,
            state: State::default(),
            paths: vec![],
            tokens: vec![],
        })
    }
    // Shortest path over a bounded lookahead, retaining the cheapest
    // history per position. End the search early at a long match.
    fn parse(&mut self, rc: &mut Range, data: &[u8], start: usize, base: usize) -> Result<usize> {
        if SPLIT_TREE && self.finder.tree && self.finder.split {
            self.search::<true>(rc, data, start, base)
        } else {
            self.search::<false>(rc, data, start, base)
        }
    }

    fn search<const SPLIT: bool>(
        &mut self,
        rc: &mut Range,
        data: &[u8],
        start: usize,
        base: usize,
    ) -> Result<usize> {
        let horizon = (data.len() - start).min(self.finder.horizon);
        let blank = Path {
            cost: u32::MAX,
            resumed: 0,
            state: self.state,
            token: Token::End,
        };
        self.paths.clear();
        self.paths.resize(horizon + MAX_LEN, blank);
        self.paths[0].cost = 0;
        let mut end = horizon;
        let mut indexed = horizon;
        // Slot prices expire when emission updates the probability model.
        let mut slots = [[0; 64]; 4];
        // Table lookups can run ahead of tree walks. A match that stops
        // the search consumes at least nice bytes, so cap the batch at
        // that length and drain its remaining heads in the skip loop.
        let mut batch = [Heads::default(); 32];
        let mut heads = [].iter();
        for j in 0..horizon {
            let at = start + j;
            let pos = base + at;
            // Stage the independent prefix and root loads together.
            let (pair, mut d) = {
                if cfg!(target_arch = "aarch64") && self.finder.tree && heads.len() == 0 {
                    let count = self.finder.nice.min(batch.len()).min(horizon - j);
                    for (k, head) in batch[..count].iter_mut().enumerate() {
                        *head = self.finder.insert::<false>(&data[at + k..], pos + k);
                    }
                    heads = batch[..count].iter();
                }
                match heads.next() {
                    Some(&head) => self.finder.walk::<true>(data, at, pos, head),
                    None => self.finder.index::<true>(data, at, pos),
                }
            };
            let steps = &mut self.paths[j..];
            let from = steps[0];
            let limit = MAX_LEN.min(data.len() - at);
            let mut best = 1;
            let mut long = None;
            for (k, &dist) in from.state.reps.iter().enumerate() {
                if dist > at || data[at] != data[at - dist] {
                    continue;
                }
                let n = length(data, at, dist, limit);
                if n >= self.finder.nice {
                    long = Some(Token::Rep(k, n));
                    break;
                }
                // Prefer a single longer match to splitting a run into
                // two tokens at the same distance. Only prune when the
                // far endpoint already has a path, even past the horizon.
                if SPLIT
                    && k == 0
                    && from.token.len() >= 2
                    && from.resumed == 0
                    && steps[n].cost != u32::MAX
                {
                    best = best.max(n);
                    continue;
                }
                from.runs::<SPLIT>(
                    &mut self.model,
                    &mut slots,
                    at,
                    steps,
                    if k == 0 { 1 } else { 2 },
                    Token::Rep(k, n),
                )?;
                if SPLIT && n >= 2 {
                    from.resume(
                        &mut self.model,
                        data,
                        at,
                        &mut steps[..=horizon - j],
                        Token::Rep(k, n),
                    )?;
                }
                best = best.max(n)
            }
            if long.is_none() && pair <= at && pair <= self.finder.dict && best < 2 {
                from.runs::<SPLIT>(
                    &mut self.model,
                    &mut slots,
                    at,
                    steps,
                    2,
                    Token::Match(pair, 2),
                )?;
                if self.finder.tree {
                    best = 2;
                }
            }
            if long.is_none() {
                let count = if SPLIT_TREE && self.finder.tree {
                    self.finder.candidates.len()
                } else {
                    self.finder.depth
                };
                for index in 0..count {
                    if best >= limit {
                        break;
                    }
                    let n = if self.finder.tree {
                        #[cfg(target_arch = "aarch64")]
                        let (dist, n) = self.finder.candidates[index];
                        #[cfg(not(target_arch = "aarch64"))]
                        let Some(&(dist, n)) = self.finder.candidates.get(index) else {
                            break;
                        };
                        d = dist;
                        n
                    } else {
                        if d > at || d > self.finder.dict {
                            break;
                        }
                        if data[at + best] == data[at + best - d] {
                            length(data, at, d, limit)
                        } else {
                            0
                        }
                    };
                    if n > best {
                        if n >= self.finder.nice {
                            long = Some(Token::Match(d, n));
                            break;
                        }
                        from.runs::<SPLIT>(
                            &mut self.model,
                            &mut slots,
                            at,
                            steps,
                            (best + 1).max(3),
                            Token::Match(d, n),
                        )?;
                        if SPLIT {
                            from.resume(
                                &mut self.model,
                                data,
                                at,
                                &mut steps[..=horizon - j],
                                Token::Match(d, n),
                            )?;
                        }
                        best = best.max(n)
                    }
                    if !self.finder.tree {
                        d += self.finder.links[(pos - d) % self.finder.dict] as usize;
                    }
                }
            }
            if let Some(t) = long {
                end = j + t.len();
                from.offer::<SPLIT>(&mut self.model, data, at, steps, t)?;
                indexed = j + 1;
                break;
            }
            // Let the last tree matches reach past the search horizon.
            // Index the extra bytes once, after choosing the endpoint.
            if self.finder.tree && self.finder.automatic_tree {
                end = end.max(j + best);
            }
            from.offer::<SPLIT>(&mut self.model, data, at, steps, Token::Literal(data[at]))?;
            if SPLIT && steps[1].state.reps[0] != from.state.reps[0] {
                from.resume(
                    &mut self.model,
                    data,
                    at,
                    &mut steps[..=horizon - j],
                    Token::Literal(data[at]),
                )?;
            }
        }
        for k in indexed..end {
            let at = start + k;
            if cfg!(target_arch = "aarch64") {
                let head = heads
                    .next()
                    .copied()
                    .unwrap_or_else(|| self.finder.insert::<false>(&data[at..], base + at));
                self.finder.walk::<false>(data, at, base + at, head);
            } else {
                self.finder.index::<false>(data, at, base + at);
            }
        }
        self.tokens.clear();
        let mut p = end;
        while p > 0 {
            let path = self.paths[p];
            if SPLIT_TREE && path.resumed != 0 {
                let m = path.resumed as usize;
                self.tokens.push(Token::Rep(0, m));
                p -= m;
                if !matches!(path.token, Token::Literal(_)) {
                    p -= 1;
                    self.tokens.push(Token::Literal(data[start + p]));
                }
            }
            let t = path.token;
            self.tokens.push(t);
            p -= t.len()
        }
        let mut at = start;
        for &t in self.tokens.iter().rev() {
            symbol(&mut self.model, rc, self.state, data, at, t)?;
            self.state.advance(t);
            at += t.len()
        }
        Ok(at)
    }
}

// Retain at most the preset dictionary plus one LZMA2 packet of lookahead.
// Preserve the four position bits across a dictionary slide.
struct Source<R> {
    r: R,
    data: Vec<u8>,
    at: usize,
    base: usize,
    dict: usize,
    filters: Vec<(usize, [u8; 256])>,
    check: decoder::Check,
    idle: bool,
}
impl<R: Read> Source<R> {
    fn new(r: R, o: Options) -> Self {
        Self {
            r,
            data: vec![],
            at: 0,
            base: 0,
            dict: o.dict(),
            filters: o
                .delta
                .into_iter()
                .filter(|&d| d != 0)
                .map(|d| (d, [0; 256]))
                .collect(),
            idle: false,
            check: decoder::Check::new(if o.format == Format::Raw || o.format == Format::Lzma {
                0
            } else {
                o.check
            }),
        }
    }
    fn fill(&mut self) -> Result<bool> {
        if self.at < self.data.len() {
            return Ok(true);
        }
        if self.at > self.dict {
            let drop = (self.at - self.dict) & !15;
            self.data.copy_within(drop.., 0);
            self.at -= drop;
            self.base += drop;
            self.data.truncate(self.at)
        }
        let result = self
            .r
            .by_ref()
            .take(2 * MIB as u64)
            .read_to_end(&mut self.data);
        self.idle = result.is_err();
        if let Err(e) = result {
            if e.kind() != io::ErrorKind::TimedOut || self.at == self.data.len() {
                return Err(e);
            }
        }
        let bytes = &mut self.data[self.at..];
        self.check.update(bytes);
        for (distance, ring) in &mut self.filters {
            for (k, b) in bytes.iter_mut().enumerate() {
                let p = self.base + self.at + k;
                let original = *b;
                *b = b.wrapping_sub(ring[p.wrapping_sub(*distance) & 255]);
                ring[p & 255] = original;
            }
        }
        Ok(self.at < self.data.len())
    }
}

fn legacy(input: impl Read, w: &mut impl Write, o: Options) -> Result<()> {
    if o.format != Format::Raw {
        w.write_all(&[o.prop])?;
        w.write_all(&(dictionary(property(o.dict())) as u32).to_le_bytes())?;
        w.write_all(&u64::MAX.to_le_bytes())?;
    }
    let mut source = Source::new(input, o);
    let mut parser = Parser::new(o)?;
    let mut rc = Range::new();
    while source.fill()? {
        if source.base == 0 && source.at == 0 && parser.finder.automatic_tree {
            parser.finder.tree = source.data.len() > 65536;
        }
        source.at = parser.parse(&mut rc, &source.data, source.at, source.base)?;
        if rc.bytes.len() >= 65536 {
            w.write_all(&rc.bytes)?;
            rc.bytes.clear()
        }
    }
    symbol(
        &mut parser.model,
        &mut rc,
        parser.state,
        &source.data,
        source.at,
        Token::End,
    )?;
    rc.finish();
    w.write_all(&rc.bytes)
}

// LZMA2 packet limits and controls from the LZMA2 format article.
// Leave headroom for a complete parser step and range finalization.
fn chunks(input: impl Read, w: &mut impl Write, o: Options) -> Result<(usize, usize, Vec<u8>)> {
    let mut src = Source::new(input, o);
    let mut parser = Parser::new(o)?;
    let mut props = true;
    let mut packed = 0;
    loop {
        // At an exact packet boundary there are no new bytes to encode.
        // Timed disarms on timeout, so the next read waits for input.
        let available = match src.fill() {
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                w.flush()?;
                src.fill()?
            }
            result => result?,
        };
        if !available {
            break;
        }
        let first = packed == 0;
        let start = src.at;
        if first && parser.finder.automatic_tree {
            parser.finder.tree = src.data.len() > 65536;
        }
        let mut rc = Range::new();
        let store = parser.finder.incompressible(&src.data, start, src.base);
        if store {
            // Sample one suffix in four. Keep absolute positions so
            // the existing tree links still refer to the right bytes.
            let finder = &mut parser.finder;
            src.at += 65536;
            finder
                .children
                .resize(finder.dict.min(src.base + src.at), [0; 2]);
            for at in (start..src.at).step_by(4) {
                // Preserve the long-match tree for repeated noise. Stored
                // packets do not need a dense index of short prefixes.
                let pos = src.base + at;
                if SPLIT_TREE {
                    let head = finder.insert::<true>(&src.data[at..], pos);
                    finder.walk::<false>(&src.data, at, pos, head);
                } else {
                    finder.index::<false>(&src.data, at, pos);
                }
            }
        } else {
            while src.at < src.data.len() && rc.bytes.len() + rc.run < 60 * 1024 {
                src.at = parser.parse(&mut rc, &src.data, src.at, src.base)?;
            }
            rc.finish();
        }
        let raw = &src.data[start..src.at];
        let size = raw.len() - 1;
        if store || (rc.bytes.len() >= raw.len() && raw.len() <= 65536) {
            w.write_all(&[if first { 1 } else { 2 }])?;
            w.write_all(&(size as u16).to_be_bytes())?;
            w.write_all(raw)?;
            packed += 3 + raw.len();
            props = true;
            parser.state = State::default();
            parser.model = Model::new(o.prop, true)?;
        } else {
            require(rc.bytes.len() <= 65536)?;
            let tag = if first {
                224
            } else if props {
                192
            } else {
                128
            };
            w.write_all(&[tag | (size >> 16) as u8])?;
            w.write_all(&(size as u16).to_be_bytes())?;
            w.write_all(&((rc.bytes.len() - 1) as u16).to_be_bytes())?;
            if props {
                w.write_all(&[o.prop])?;
                packed += 1;
                props = false
            }
            w.write_all(&rc.bytes)?;
            packed += 5 + rc.bytes.len()
        }
        if src.idle && src.at == src.data.len() {
            w.flush()?
        }
    }
    w.write_all(&[0])?;
    Ok((packed + 1, src.at + src.base, src.check.bytes()?))
}

fn trailer(
    w: &mut impl Write,
    records: &mut Vec<u8>,
    header: usize,
    (packed, n, crc): (usize, usize, Vec<u8>),
) -> Result<()> {
    w.write_all(&[0; 3][..packed.wrapping_neg() & 3])?;
    w.write_all(&crc)?;
    if records.len() > 8 * MIB {
        return Err(error("Index exceeds memory limit"));
    }
    put(records, (header + packed + crc.len()) as u64);
    put(records, n as u64);
    Ok(())
}
// Intersect the repeating block-list intervals with the per-worker limit.
struct Splits<'a> {
    list: &'a [usize],
    left: usize,
    max: usize,
}
impl Splits<'_> {
    fn next(&mut self) -> u64 {
        if self.left == 0 {
            let n = self.list.first().copied().unwrap_or(0);
            self.left = if n == 0 { usize::MAX } else { n };
            if self.list.len() > 1 {
                self.list = &self.list[1..]
            }
        }
        let n = self.left.min(self.max);
        self.left -= n;
        n as u64
    }
}
pub fn write(input: impl Read, mut w: impl Write, o: Options, blocks: &[usize]) -> Result<()> {
    use io::BufRead;
    if o.format == Format::Lzma || o.lzma1 {
        return legacy(input, &mut w, o);
    }
    if o.format == Format::Raw {
        return chunks(input, &mut w, o).map(|_| ());
    }
    start(&mut w, o.check)?;
    let mut r = BufReader::new(input);
    let mut records = vec![];
    let mut count = 0;
    let mut split = Splits {
        list: blocks,
        left: 0,
        max: o.block(),
    };
    // Oversized blocks use the streaming path so a requested size
    // cannot turn into an unbounded allocation.
    if !o.threaded() || o.block() > 256 * MIB {
        loop {
            // A block split can put the same idle read between blocks.
            let next = match r.fill_buf() {
                Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                    w.flush()?;
                    r.fill_buf()?
                }
                result => result?,
            };
            if next.is_empty() {
                break;
            }
            let h = block_header(o, None);
            w.write_all(&h)?;
            let stats = chunks(r.by_ref().take(split.next()), &mut w, o)?;
            trailer(&mut w, &mut records, h.len(), stats)?;
            count += 1;
        }
    } else {
        let workers = o.workers();
        while !r.fill_buf()?.is_empty() {
            std::thread::scope(|scope| -> Result<()> {
                let mut jobs = vec![];
                for _ in 0..workers {
                    let mut data = vec![];
                    r.by_ref().take(split.next()).read_to_end(&mut data)?;
                    if data.is_empty() {
                        break;
                    }
                    let encode = move || {
                        let mut bytes = vec![];
                        let stats = chunks(data.as_slice(), &mut bytes, o)?;
                        Ok::<_, io::Error>((bytes, stats))
                    };
                    if jobs.is_empty() && (workers == 1 || r.fill_buf()?.is_empty()) {
                        let (bytes, stats) = encode()?;
                        let h = block_header(o, Some((stats.0, stats.1)));
                        w.write_all(&h)?;
                        w.write_all(&bytes)?;
                        trailer(&mut w, &mut records, h.len(), stats)?;
                        count += 1;
                        break;
                    }
                    jobs.push(std::thread::Builder::new().spawn_scoped(scope, encode)?);
                }
                for job in jobs {
                    let (bytes, stats) = job
                        .join()
                        .map_err(|_| error("Compression worker failed"))??;
                    let h = block_header(o, Some((stats.0, stats.1)));
                    w.write_all(&h)?;
                    w.write_all(&bytes)?;
                    trailer(&mut w, &mut records, h.len(), stats)?;
                    count += 1;
                }
                Ok(())
            })?;
        }
    }
    end(&mut w, o.check, count, &records)
}
#[test]
fn match_run_prices_agree_with_individual_tokens() {
    check_run_prices::<false>();
    check_run_prices::<true>();
}

#[cfg(test)]
fn check_run_prices<const LOG: bool>() {
    // Use the default tree and direct-bit walks as the independent cost.
    struct Bitwise<const EXACT: bool>(Price<EXACT>);
    impl<const EXACT: bool> Bits for Bitwise<EXACT> {
        const UPDATE: bool = false;
        fn split(&mut self, p: Option<u16>, bit: usize) -> Result<usize> {
            self.0.split(p, bit)
        }
    }
    let mut model = Model::new(DEFAULT_PROP, true).unwrap();
    let from = Path {
        cost: 37,
        resumed: 0,
        state: State::default(),
        token: Token::End,
    };
    let mut rc = Range::new();
    for (pos, t) in [
        Token::Rep(0, 21),
        Token::Match(1, 10),
        Token::Match(63, 17),
        Token::Rep(2, 9),
        Token::Match(1_234_567, MAX_LEN),
        Token::Rep(1, 7),
        Token::Rep(3, 18),
    ]
    .into_iter()
    .enumerate()
    {
        let first = match t {
            Token::Rep(0, _) => 1,
            Token::Rep(..) => 2,
            _ => 3,
        };
        for _ in 0..3 {
            let mut paths = vec![
                Path {
                    cost: u32::MAX,
                    ..from
                };
                t.len() + 1
            ];
            from.runs::<LOG>(&mut model, &mut [[0; 64]; 4], pos, &mut paths, first, t)
                .unwrap();
            for (n, path) in paths.iter().enumerate().skip(first) {
                assert_eq!(path.token.len(), n);
                let mut price = Bitwise(Price::<LOG>(from.cost));
                model
                    .token(&mut price, from.state, pos, 0, 0, path.token)
                    .unwrap();
                let Bitwise(Price(expected)) = price;
                assert_eq!(path.cost, expected);
            }
            model.token(&mut rc, from.state, pos, 0, 0, t).unwrap();
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[test]
fn early_match_indexes_only_the_consumed_prefix() {
    let mut data: Vec<u8> = (0..70).collect();
    data.extend_from_within(..9);
    data.extend(100..=250);
    let mut parser = Parser::new(Options::default()).unwrap();
    parser.finder.tree = true;
    parser.finder.nice = 8;
    let mut expected = Finder::new(Options::default());
    expected.tree = true;
    expected.nice = 8;
    let mut start = 0;
    while start < data.len() {
        let end = parser.parse(&mut Range::new(), &data, start, 0).unwrap();
        if start == 0 {
            assert_eq!(end, 79);
        }
        for at in start..end {
            expected.index::<true>(&data, at, at);
        }
        assert_eq!(parser.finder.pairs, expected.pairs);
        assert_eq!(parser.finder.heads, expected.heads);
        assert_eq!(parser.finder.prefixes, expected.prefixes);
        assert_eq!(parser.finder.children, expected.children);
        start = end;
    }
}

#[test]
fn match_crossing_the_lookahead_is_kept() {
    let mut data: Vec<u8> = (0..250).collect();
    data.extend_from_within(..32);
    let mut parser = Parser::new(Options::default()).unwrap();
    parser.finder.tree = true;
    let end = parser.parse(&mut Range::new(), &data, 0, 0).unwrap();
    assert_eq!(end, data.len());
    assert!(matches!(parser.tokens.first(), Some(Token::Match(250, 32))));
}

#[cfg(target_arch = "aarch64")]
#[test]
fn distant_match_can_resume_after_one_different_byte() {
    let mut data = vec![0; 8192];
    data[..12].copy_from_slice(b"abcdX1234567");
    data[8180..8183].copy_from_slice(b"abc");
    data.extend_from_slice(b"abcdY1234567");
    let mut parser = Parser::new(Options::default()).unwrap();
    parser.finder.tree = true;
    parser.state.reps[0] = 12;
    for i in 0..8192 {
        parser.finder.index::<false>(&data, i, i);
    }
    parser.parse(&mut Range::new(), &data, 8192, 0).unwrap();
    assert!(
        matches!(
            parser.tokens.as_slice(),
            [
                Token::Rep(0, 7),
                Token::Literal(b'Y'),
                Token::Match(8192, 4)
            ]
        ),
        "{:?}",
        parser.tokens
    );
}

#[cfg(target_arch = "aarch64")]
#[test]
fn short_prefixes_do_not_exhaust_the_long_match_budget() {
    let data = b"abcde\xff!abcdX!abcY!abcde\xff";
    let mut finder = Finder::new(Options::default());
    finder.tree = true;
    finder.depth = 1;
    let at = data.len() - 6;
    for i in 0..=at {
        finder.index::<true>(data, i, i);
    }
    assert_eq!(finder.candidates, [(5, 3), (11, 4), (18, 6)]);
}

#[test]
fn tree_orders_suffixes_at_word_and_tail_mismatches() {
    // Replacing the middle key must preserve both neighbours, including
    // when a later byte orders the opposite way from the first mismatch.
    for prefix in [3, 7, 8, 15, 16, 21] {
        let mut data = Vec::new();
        let mut finder = Finder::new(Options::default());
        finder.tree = true;
        for b in [1u8, 3, 2, 2, 1, 3] {
            let at = data.len();
            data.extend(std::iter::repeat_n(42, prefix));
            data.extend([b, 4 - b]);
            for j in at..data.len() {
                finder.index::<true>(&data, j, j);
                if j == at && at >= 4 * (prefix + 2) {
                    assert!(finder.candidates.contains(&(4 * (prefix + 2), prefix + 2)));
                }
            }
        }
    }
}

#[test]
fn tree_keeps_neighbours_of_a_replaced_suffix() {
    // The newer "aaaa" replaces the older root at the nice length.
    // "aaab" must remain reachable through the root's right subtree.
    let data = b"aaabXaaaaYaaaaZaaab";
    let mut finder = Finder::new(Options {
        search: Search {
            finder: Some(FinderKind::Bt2),
            nice: 4,
            ..Search::default()
        },
        ..Options::default()
    });
    for at in 0..=15 {
        finder.index::<true>(data, at, at);
    }
    assert!(finder.candidates.contains(&(15, 4)));
}
