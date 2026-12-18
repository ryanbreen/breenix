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
struct Price(u32);
impl Bits for Price {
    const UPDATE: bool = false;
    #[inline(always)]
    fn split(&mut self, p: Option<u16>, bit: usize) -> Result<usize> {
        let prob = u32::from(p.unwrap_or((TOTAL / 2) as u16));
        let mass = if bit == 0 { prob } else { TOTAL - prob };
        self.0 += PRICES[mass as usize];
        Ok(bit)
    }
}

// Direct short matches and a chain or tree of suffixes. Links are relative,
// so the window can slide without revisiting any entry in the hash table.
struct Finder {
    pairs: Vec<usize>,
    heads: Vec<usize>,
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
            links: vec![],
            dict: o.dict(),
            depth,
            nice,
        }
    }
    fn insert(&mut self, s: &[u8], pos: usize) -> (usize, usize) {
        let mut pair = 0;
        let mut prev = 0;
        if s.len() >= 2 {
            let key = u16::from_le_bytes([s[0], s[1]]) as usize;
            pair = std::mem::replace(&mut self.pairs[key], pos + 1);
            if s.len() >= self.width {
                let mut word = key as u32;
                for (k, &b) in s[2..self.width].iter().enumerate() {
                    word |= u32::from(b) << (16 + 8 * k)
                }
                // Multiplicative hash, using the golden ratio fraction.
                let h = word.wrapping_mul(0x9e3779b9) >> (32 - self.heads.len().ilog2());
                prev = std::mem::replace(&mut self.heads[h as usize], pos + 1);
            }
        }
        let link = (pos + 1 - prev).min(self.dict + 1) as u32;
        if self.tree {
            return (pos + 1 - pair, link as usize);
        }
        if self.links.len() < self.dict {
            self.links.push(link)
        } else {
            self.links[pos % self.dict] = link
        }
        (pos + 1 - pair, link as usize)
    }
    // Insert the suffix as a new binary tree root. Partition the old
    // tree along the search path, keeping only in-window children.
    fn index(&mut self, data: &[u8], at: usize, pos: usize) -> (usize, usize) {
        let (pair, mut d) = self.insert(&data[at..], pos);
        if !self.tree {
            return (pair, d);
        }
        self.candidates.clear();
        let limit = MAX_LEN.min(data.len() - at);
        let mut best = 2;
        if self.children.len() < self.dict {
            self.children.push([0; 2]);
        }
        self.children[pos % self.dict] = [0; 2];
        let mut holes = [(pos, 0), (pos, 1)];
        let len = self.nice.min(limit);
        for _ in 0..self.depth {
            if d > at || d >= self.dict {
                break;
            }
            let old = pos - d;
            let n = length(data, at, d, limit);
            if n > best {
                self.candidates.push((d, n));
                best = n;
            }
            if n >= len {
                // Replace an equal key, retaining both of its neighbours.
                // Links are distances from the parent that owns the edge.
                let children = self.children[old % self.dict];
                for ((parent, edge), child) in holes.into_iter().zip(children) {
                    let distance = parent - old + child as usize;
                    self.children[parent % self.dict][edge] = if child != 0 && distance < self.dict
                    {
                        distance as u32
                    } else {
                        0
                    };
                }
                return (pair, d);
            }
            let side = usize::from(data[at + n - d] > data[at + n]);
            let (parent, edge) = holes[side];
            self.children[parent % self.dict][edge] = (parent - old) as u32;
            holes[side] = (old, 1 - side);
            let next = self.children[old % self.dict][1 - side];
            if next == 0 {
                break;
            }
            d += next as usize;
        }
        for (p, edge) in holes {
            self.children[p % self.dict][edge] = 0
        }
        (pair, d)
    }
}

#[derive(Clone, Copy)]
struct Path {
    cost: u32,
    state: State,
    token: Token,
}
impl Path {
    fn offer(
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
        let mut price = Price(self.cost);
        symbol(model, &mut price, self.state, data, pos, t)?;
        if price.0 < to.cost {
            *to = Path {
                cost: price.0,
                state: self.state,
                token: t,
            };
            to.state.advance(t)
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
fn length(data: &[u8], p: usize, d: usize, limit: usize) -> usize {
    if d > p {
        return 0;
    }
    let a = &data[p..p + limit];
    let b = &data[p - d..p - d + limit];
    let mut n = 0;
    for (x, y) in a.chunks_exact(8).zip(b.chunks_exact(8)) {
        let diff =
            u64::from_le_bytes(x.try_into().unwrap()) ^ u64::from_le_bytes(y.try_into().unwrap());
        if diff != 0 {
            return n + diff.trailing_zeros() as usize / 8;
        }
        n += 8;
    }
    while n < limit && a[n] == b[n] {
        n += 1
    }
    n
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
        // Choose once per dictionary. A chain needs half the link storage
        // for inputs that fit in a single stored LZMA2 packet. Larger
        // blocks benefit from partitioning long chains of common triples.
        if base == 0 && start == 0 && self.finder.automatic_tree {
            self.finder.tree = data.len() > 65536;
        }
        let horizon = (data.len() - start).min(self.finder.horizon);
        let blank = Path {
            cost: u32::MAX,
            state: self.state,
            token: Token::End,
        };
        self.paths.clear();
        self.paths.resize(horizon + MAX_LEN, blank);
        self.paths[0].cost = 0;
        let mut end = horizon;
        for j in 0..horizon {
            let at = start + j;
            let pos = base + at;
            let (pair, mut d) = self.finder.index(data, at, pos);
            let steps = &mut self.paths[j..];
            let from = steps[0];
            let limit = MAX_LEN.min(data.len() - at);
            let mut best = 1;
            let mut long = None;
            for (k, &dist) in from.state.reps.iter().enumerate() {
                let n = length(data, at, dist, limit);
                if n >= self.finder.nice {
                    long = Some(Token::Rep(k, n));
                    break;
                }
                for len in (if k == 0 { 1 } else { 2 })..=n {
                    from.offer(&mut self.model, data, at, steps, Token::Rep(k, len))?;
                }
                best = best.max(n)
            }
            if long.is_none() && pair <= at && pair <= self.finder.dict && best < 2 {
                from.offer(&mut self.model, data, at, steps, Token::Match(pair, 2))?;
            }
            if long.is_none() {
                for index in 0..self.finder.depth {
                    if best >= limit {
                        break;
                    }
                    let n = if self.finder.tree {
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
                        for len in (best + 1).max(3)..=n {
                            from.offer(&mut self.model, data, at, steps, Token::Match(d, len))?;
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
                from.offer(&mut self.model, data, at, steps, t)?;
                for k in 1..t.len() {
                    self.finder.index(data, at + k, pos + k);
                }
                break;
            }
            from.offer(&mut self.model, data, at, steps, Token::Literal(data[at]))?;
        }
        self.tokens.clear();
        let mut p = end;
        while p > 0 {
            let t = self.paths[p].token;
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
        let mut rc = Range::new();
        while src.at < src.data.len() && rc.bytes.len() + rc.run < 60 * 1024 {
            src.at = parser.parse(&mut rc, &src.data, src.at, src.base)?;
        }
        rc.finish();
        let raw = &src.data[start..src.at];
        let size = raw.len() - 1;
        if rc.bytes.len() >= raw.len() && raw.len() <= 65536 {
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
        finder.index(data, at, at);
    }
    assert!(finder.candidates.contains(&(15, 4)));
}
