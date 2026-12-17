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
struct Price(u32);
impl Bits for Price {
    const UPDATE: bool = false;
    fn split(&mut self, p: Option<u16>, bit: usize) -> Result<usize> {
        let prob = u32::from(p.unwrap_or((TOTAL / 2) as u16));
        let mass = if bit == 0 { prob } else { TOTAL - prob };
        let log = mass.ilog2();
        self.0 += (12 - log) * 64 - ((mass << 6) >> log);
        Ok(bit)
    }
}

// A direct pair lookup and a chain of prior triples. Links are relative,
// so the window can slide without revisiting any entry in the hash table.
struct Finder {
    pairs: Vec<usize>,
    heads: Vec<usize>,
    links: Vec<u32>,
    dict: usize,
    depth: usize,
    nice: usize,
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
        Self {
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
            if s.len() >= 3 {
                let word = key as u32 | (s[2] as u32) << 16;
                // Multiplicative hash, using the golden ratio fraction.
                let h = word.wrapping_mul(0x9e3779b9) >> (32 - self.heads.len().ilog2());
                prev = std::mem::replace(&mut self.heads[h as usize], pos + 1);
            }
        }
        let link = (pos + 1 - prev).min(self.dict + 1) as u32;
        if self.links.len() < self.dict {
            self.links.push(link)
        } else {
            self.links[pos % self.dict] = link
        }
        (pos + 1 - pair, link as usize)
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
    let mut n = 0;
    while n < limit && data[p + n] == data[p + n - d] {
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
            model: Model::new(DEFAULT_PROP, true)?,
            state: State::default(),
            paths: vec![],
            tokens: vec![],
        })
    }
    // Shortest path over a bounded lookahead, retaining the cheapest
    // history per position. End the search early at a long match.
    fn parse(&mut self, rc: &mut Range, data: &[u8], start: usize, base: usize) -> Result<usize> {
        let horizon = (data.len() - start).min(if self.finder.depth < 32 { 32 } else { 256 });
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
            let (pair, mut d) = self.finder.insert(&data[at..], pos);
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
                for _ in 0..self.finder.depth {
                    if d > at || d > self.finder.dict || best >= limit {
                        break;
                    }
                    if data[at + best] == data[at + best - d] {
                        let n = length(data, at, d, limit);
                        if n >= self.finder.nice {
                            long = Some(Token::Match(d, n));
                            break;
                        }
                        for len in (best + 1).max(3)..=n {
                            from.offer(&mut self.model, data, at, steps, Token::Match(d, len))?;
                        }
                        best = best.max(n)
                    }
                    d += self.finder.links[(pos - d) % self.finder.dict] as usize;
                }
            }
            if let Some(t) = long {
                end = j + t.len();
                from.offer(&mut self.model, data, at, steps, t)?;
                for k in 1..t.len() {
                    self.finder.insert(&data[at + k..], pos + k);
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
// Slide by whole multiples of four to preserve the default pb context.
struct Source<R> {
    r: R,
    data: Vec<u8>,
    at: usize,
    base: usize,
    dict: usize,
}
impl<R: Read> Source<R> {
    fn new(r: R, o: Options) -> Self {
        Self {
            r,
            data: vec![],
            at: 0,
            base: 0,
            dict: o.dict(),
        }
    }
    fn fill(&mut self) -> Result<bool> {
        if self.at < self.data.len() {
            return Ok(true);
        }
        if self.at > self.dict {
            let drop = (self.at - self.dict) & !3;
            self.data.copy_within(drop.., 0);
            self.at -= drop;
            self.base += drop;
            self.data.truncate(self.at)
        }
        self.r
            .by_ref()
            .take(2 * MIB as u64)
            .read_to_end(&mut self.data)?;
        Ok(self.at < self.data.len())
    }
}

fn legacy(input: impl Read, w: &mut impl Write, o: Options) -> Result<()> {
    w.write_all(&[DEFAULT_PROP])?;
    w.write_all(&(o.dict() as u32).to_le_bytes())?;
    w.write_all(&u64::MAX.to_le_bytes())?;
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
fn chunks(input: impl Read, w: &mut impl Write, o: Options) -> Result<(usize, usize, u64)> {
    let mut src = Source::new(input, o);
    let mut parser = Parser::new(o)?;
    let mut props = true;
    let mut sum = 0;
    let mut packed = 0;
    while src.fill()? {
        let first = packed == 0;
        let start = src.at;
        let mut rc = Range::new();
        while src.at < src.data.len() && rc.bytes.len() + rc.run < 60 * 1024 {
            src.at = parser.parse(&mut rc, &src.data, src.at, src.base)?;
        }
        rc.finish();
        let raw = &src.data[start..src.at];
        sum = bu_crc::crc64(sum, raw);
        let size = raw.len() - 1;
        if rc.bytes.len() >= raw.len() && raw.len() <= 65536 {
            w.write_all(&[if first { 1 } else { 2 }])?;
            w.write_all(&(size as u16).to_be_bytes())?;
            w.write_all(raw)?;
            packed += 3 + raw.len();
            props = true;
            parser.state = State::default();
            parser.model = Model::new(DEFAULT_PROP, true)?;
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
                w.write_all(&[DEFAULT_PROP])?;
                packed += 1;
                props = false
            }
            w.write_all(&rc.bytes)?;
            packed += 5 + rc.bytes.len()
        }
    }
    w.write_all(&[0])?;
    Ok((packed + 1, src.at + src.base, sum))
}

fn trailer(
    w: &mut impl Write,
    records: &mut Vec<u8>,
    header: usize,
    (packed, n, crc): (usize, usize, u64),
) -> Result<()> {
    w.write_all(&[0; 3][..packed.wrapping_neg() & 3])?;
    w.write_all(&crc.to_le_bytes())?;
    if records.len() > 8 * MIB {
        return Err(error("Index exceeds memory limit"));
    }
    put(records, (header + packed + 8) as u64);
    put(records, n as u64);
    Ok(())
}
pub fn write(input: impl Read, mut w: impl Write, o: Options) -> Result<()> {
    use io::BufRead;
    if o.format == Format::Lzma {
        return legacy(input, &mut w, o);
    }
    start(&mut w)?;
    let mut r = BufReader::new(input);
    let mut records = vec![];
    let mut count = 0;
    if o.threads == 1 {
        if !r.fill_buf()?.is_empty() {
            let h = block_header(o.dict(), None);
            w.write_all(&h)?;
            let stats = chunks(r, &mut w, o)?;
            trailer(&mut w, &mut records, h.len(), stats)?;
            count = 1;
        }
    } else {
        let workers = o.workers();
        while !r.fill_buf()?.is_empty() {
            std::thread::scope(|scope| -> Result<()> {
                let mut jobs = vec![];
                for _ in 0..workers {
                    let mut data = vec![];
                    r.by_ref().take(o.block() as u64).read_to_end(&mut data)?;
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
                        let h = block_header(o.dict(), Some((stats.0, stats.1)));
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
                    let h = block_header(o.dict(), Some((stats.0, stats.1)));
                    w.write_all(&h)?;
                    w.write_all(&bytes)?;
                    trailer(&mut w, &mut records, h.len(), stats)?;
                    count += 1;
                }
                Ok(())
            })?;
        }
    }
    end(&mut w, count, &records)
}
