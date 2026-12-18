//! Inverse of Pavlov's range decoder. The interval's low endpoint has
//! an extra carry bit. Delay publishing a byte while a carry could
//! propagate through the following run of FF bytes.
use super::{container::*, model::*, *};
use io::{BufReader, Result};
mod finder;
mod parser;
use finder::Finder;
use parser::Parser;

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
                let head = finder.insert::<true>(&src.data[at..], pos);
                finder.walk::<false>(&src.data, at, pos, head);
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
    assert_eq!(finder.candidates.all(), [(5, 3), (11, 4), (18, 6)]);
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
                    assert!(finder
                        .candidates
                        .all()
                        .contains(&(4 * (prefix + 2), prefix + 2)));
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
    assert!(finder.candidates.all().contains(&(15, 4)));
}
