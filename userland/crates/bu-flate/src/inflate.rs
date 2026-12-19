//! RFC 1951 decoding. Most tokens go through `tokens`, which
//! needs spare bytes in the input span and spare room in the output.
//! `careful` decodes the rest one bit at a time, so it does not read past
//! the last code. A trailer, a stored block, or another member may follow.
use super::*;

struct Bits<'a, R> {
    input: &'a mut R,
    low: u64,
    left: u32,
}
impl<R: BufRead> Bits<'_, R> {
    #[inline]
    fn take(&mut self, n: u8) -> io::Result<usize> {
        let n = u32::from(n);
        while self.left < n {
            self.low |= u64::from(read::<1>(self.input)?[0]) << self.left;
            self.left += 8;
        }
        let value = self.low & ((1 << n) - 1);
        self.low >>= n;
        self.left -= n;
        Ok(value as usize)
    }

    // Extend a canonical code until it falls within the codes of its
    // length (§3.2.2). Codes of one length are consecutive integers.
    fn symbol(&mut self, code: &Code) -> io::Result<usize> {
        let (mut value, mut first, mut index) = (0, 0, 0);
        for &count in &code.counts[1..=code.longest as usize] {
            let count = usize::from(count);
            value |= self.take(1)?;
            if value < first + count {
                return Ok(code.symbols[index + value - first].into());
            }
            index += count;
            first = (first + count) << 1;
            value <<= 1;
        }
        Err(corrupt())
    }

    // A code-length symbol uses at most seven bits. Read another byte
    // only if the entry selected by the available bits needs it.
    fn code_length(&mut self, table: &[u32; 128]) -> io::Result<usize> {
        let mut entry = table[self.low as usize & 127];
        if self.left < (entry & 7) {
            self.low |= u64::from(read::<1>(self.input)?[0]) << self.left;
            self.left += 8;
            entry = table[self.low as usize & 127];
        }
        self.low >>= entry & 7;
        self.left -= entry & 7;
        Ok((entry >> 3) as usize)
    }
}

// The symbols in code order, with the number of codes of each length.
struct Code {
    counts: [u16; 16],
    symbols: [u16; 288],
    longest: u32,
}

impl Code {
    // §3.2.2. Reject oversubscribed and incomplete codes, except a single
    // one-bit code or an unused distance alphabet (§3.2.7).
    fn new(lengths: &[u8], complete: bool) -> io::Result<Self> {
        let mut counts = [0; 16];
        for &len in lengths {
            counts[usize::from(len)] += 1;
        }
        counts[0] = 0;
        let mut index = [0; 17];
        let (mut used, mut longest) = (0, 0);
        for len in 1..=15 {
            index[len + 1] = index[len] + counts[len];
            used += usize::from(counts[len]) << (15 - len);
            if counts[len] != 0 {
                longest = len as u32;
            }
        }
        if used != 32768 && (complete || !(used == 0 || (used == 16384 && counts[1] == 1))) {
            return Err(corrupt());
        }
        let mut symbols = [0; 288];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len != 0 {
                let at = &mut index[usize::from(len)];
                symbols[usize::from(*at)] = symbol as u16;
                *at += 1;
            }
        }
        Ok(Self {
            counts,
            symbols,
            longest,
        })
    }

    // Place each code at its reversed value, since the stream holds the
    // first bit of a code lowest. Return the next code and symbol index.
    fn fill_first(
        &self,
        entries: &mut [u32],
        width: u32,
        value: impl Fn(usize, u32) -> u32,
    ) -> (u32, usize) {
        entries[0] = INVALID;
        let (mut code, mut index) = (0u32, 0);
        for len in 1..=width {
            // The shorter codes repeat with either value of the next bit.
            let half = 1 << (len - 1);
            entries.copy_within(..half, half);
            code <<= 1;
            for _ in 0..self.counts[len as usize] {
                let at = code.reverse_bits() >> (32 - len);
                entries[at as usize] = value(self.symbols[index].into(), len);
                code += 1;
                index += 1;
            }
        }
        (code, index)
    }
}

// Table entries pack everything one lookup can resolve.
//
//   bits  0..6   bits to consume, including a match length's extra bits
//   bits  6..12  bits before those extra bits
//   bits 12..14  number of literals
//   bits 14..22  first literal
//   bits 22..30  second literal, or the base match length minus 3
//   bit  30      neither a literal nor a match
//   bit  31      ends in a match length
//
// A distance keeps its base minus 1 from bit 12, below the same flags.
// A special entry holds END, INVALID, or the offset of a second table.
const MATCH: u32 = 1 << 31;
const SPECIAL: u32 = 1 << 30;
const END: u32 = SPECIAL | 1 << 28;
const INVALID: u32 = SPECIAL | 1 << 29;
const FIRST: u32 = 255 << 14;

// First lookups resolve this many bits. Longer codes need a second one.
const LITERAL_BITS: u32 = 11;
const DISTANCE_BITS: u32 = 9;
// A complete code has at least two symbols below each long prefix, so
// there are at most 144 second tables of 16 entries and 16 of 64.
const LITERALS: usize = (1 << LITERAL_BITS) + 144 * 16;
const DISTANCES: usize = (1 << DISTANCE_BITS) + 16 * 64;

struct Table<const N: usize> {
    entries: Box<[u32; N]>,
    code: Code,
    // Index bits of each second table.
    second: u32,
}

impl<const N: usize> Table<N> {
    fn new() -> Self {
        Self {
            entries: vec![0; N].into_boxed_slice().try_into().unwrap(),
            code: Code {
                counts: [0; 16],
                symbols: [0; 288],
                longest: 0,
            },
            second: 0,
        }
    }

    fn fill(&mut self, width: u32, value: impl Fn(usize, u32) -> u32) {
        let entries = &mut self.entries[..];
        let (mut code, mut index) = self.code.fill_first(entries, width, &value);
        let longest = self.code.longest;
        self.second = longest.saturating_sub(width);
        let mut next = 1usize << width;
        let mut prefix = usize::MAX;
        for len in width + 1..=longest {
            code <<= 1;
            for _ in 0..self.code.counts[len as usize] {
                let at = (code.reverse_bits() >> (32 - len)) as usize;
                code += 1;
                if prefix != at & ((1 << width) - 1) {
                    prefix = at & ((1 << width) - 1);
                    entries[prefix] = SPECIAL | next as u32;
                    next += 1 << self.second;
                }
                let start = entries[prefix] as usize & 0xffff;
                let entry = value(self.code.symbols[index].into(), len);
                index += 1;
                for slot in entries[start..start + (1 << self.second)]
                    .iter_mut()
                    .skip(at >> width)
                    .step_by(1 << (len - width))
                {
                    *slot = entry;
                }
            }
        }
    }
}

impl Table<LITERALS> {
    fn literals(&mut self, lengths: &[u8]) -> io::Result<()> {
        self.code = Code::new(lengths, false)?;
        self.fill(LITERAL_BITS, |symbol, len| match symbol {
            0..=255 => len | len << 6 | 1 << 12 | (symbol as u32 * 0x101) << 14,
            256 => END | len,
            257..=285 => {
                let i = symbol - 257;
                let extra = u32::from(EXTRA[i]);
                MATCH | (len + extra) | len << 6 | (LENGTH[i] as u32 - 3) << 22
            }
            _ => INVALID,
        });
        Ok(())
    }

    fn join_literals(&mut self) {
        // Join a literal with the literal or match length after it when the
        // first lookup holds both codes. The second one has a lower index,
        // so going down reads entries that are still single.
        for i in (0..1 << LITERAL_BITS).rev() {
            let entry = self.entries[i];
            if entry < SPECIAL {
                let len = entry & 63;
                let after = self.entries[i >> len];
                if after & SPECIAL == 0 && len + (after >> 6 & 63) <= LITERAL_BITS {
                    // The low 22 bits already hold both widths, the literal
                    // count, and the first byte. Drop its duplicate byte.
                    self.entries[i] = (after & !FIRST) + (entry & ((1 << 22) - 1));
                }
            }
        }
    }
}

impl Table<DISTANCES> {
    fn distances(&mut self, lengths: &[u8]) -> io::Result<()> {
        self.code = Code::new(lengths, false)?;
        self.fill(DISTANCE_BITS, |symbol, len| {
            if symbol < 30 {
                let extra = u32::from(dist_extra(symbol));
                (len + extra) | len << 6 | (DIST[symbol] as u32 - 1) << 12
            } else {
                INVALID
            }
        });
        Ok(())
    }
}

struct Trees {
    literal: Table<LITERALS>,
    distance: Table<DISTANCES>,
}

#[test]
fn wrapped_base32_joins_literal_pairs() {
    // First dynamic header from level-6 Base32 wrapped at 76 columns.
    // LF adds a 33rd literal. Skip the three block flags before reading.
    let header: &[u8] = &[
        28, 156, 87, 146, 227, 184, 18, 69, 255, 181, 28, 216, 111, 194, 145, 240, 142, 48, 196,
        254, 23, 210, 89, 29, 241, 98, 226, 77, 79, 73, 34, 128, 204, 155, 231, 176, 168, 246, 155,
        221, 132, 225, 59, 174, 144, 47, 43, 110,
    ];
    let mut bits = Bits {
        input: &mut &header[1..],
        low: u64::from(header[0] >> 3),
        left: 5,
    };
    let mut trees = Trees::new();
    trees.read(&mut bits, &mut Work::default()).unwrap();
    assert_eq!(trees.literal.second, 0);
    assert!(trees.literal.entries[..1 << LITERAL_BITS]
        .iter()
        .any(|entry| entry >> 12 & 3 == 2));
}

impl Trees {
    fn new() -> Self {
        Self {
            literal: Table::new(),
            distance: Table::new(),
        }
    }

    fn read(&mut self, bits: &mut Bits<impl BufRead>, work: &mut Work) -> io::Result<()> {
        let nl = 257 + bits.take(5)?;
        let nd = 1 + bits.take(5)?;
        let nc = 4 + bits.take(4)?;
        // Match gzip's limit even if the reserved distances go unused.
        if nl > 286 || nd > DIST.len() {
            return Err(corrupt());
        }
        let mut lengths = [0; 19];
        for &index in &ORDER[..nc] {
            lengths[index] = bits.take(3)? as u8;
        }
        let code = Code::new(&lengths, true)?;
        let mut table = [0; 128];
        code.fill_first(&mut table, 7, |symbol, len| (symbol as u32) << 3 | len);
        let mut lengths = [0; 286 + DIST.len()];
        let mut at = 0;
        while at < nl + nd {
            work.charge(1)?;
            let (value, count) = match bits.code_length(&table)? {
                16 if at == 0 => return Err(corrupt()),
                16 => (lengths[at - 1], 3 + bits.take(2)?),
                17 => (0, 3 + bits.take(3)?),
                18 => (0, 11 + bits.take(7)?),
                n => (n as u8, 1),
            };
            if at + count > nl + nd {
                return Err(corrupt());
            }
            lengths[at..at + count].fill(value);
            at += count;
        }
        if lengths[256] == 0 {
            return Err(corrupt());
        }
        self.literal.literals(&lengths[..nl])?;
        // The 2,048-entry join scan can cost more than a small block.
        // For short codes, require long distances and a narrow alphabet.
        // Allow up to 40 literals so wrapped Base32 still qualifies with LF.
        if self.literal.second != 0
            || (DIST[nd - 1] > 8192 && lengths[..256].iter().filter(|&&n| n != 0).count() <= 40)
        {
            self.literal.join_literals();
        }
        self.distance.distances(&lengths[nl..nl + nd])
    }
}

// Batch four windows per write, retaining just the most recent one.
const BATCH: usize = 4 * WINDOW;
const FULL: usize = WINDOW + BATCH;
// One pass of the token loop starts below FULL. It can append six literals
// and a match of 258 bytes, whose last chunk can spill 31 bytes further.
const ROOM: usize = FULL + 6 + 258 + CHUNK;
const CHUNK: usize = 32;

pub(super) struct Inflater {
    buf: Box<[u8; ROOM]>,
    dynamic: Option<Trees>,
}

impl Inflater {
    pub(super) fn new() -> Self {
        Self {
            buf: vec![0; ROOM].into_boxed_slice().try_into().unwrap(),
            dynamic: None,
        }
    }

    // Keep token decoding in this crate's speed-optimized profile. Dynamic
    // dispatch is confined to input refills and output flushes.
    pub(super) fn inflate(
        &mut self,
        mut input: &mut dyn BufRead,
        mut out: &mut dyn Write,
        window: usize,
        work: &mut Work,
    ) -> io::Result<()> {
        let mut bits = Bits {
            input: &mut input,
            low: 0,
            left: 0,
        };
        // Reuse storage across members, but reset the range of valid history.
        let mut history = History {
            out: &mut out,
            buf: &mut self.buf,
            pos: WINDOW,
            full: false,
        };
        let result = blocks(&mut bits, &mut history, &mut self.dynamic, window, work);
        // On a malformed stream, preserve the original 32 KiB output boundary.
        let end = if result.is_ok() {
            history.pos
        } else {
            history.pos / WINDOW * WINDOW
        };
        history.out.write_all(&history.buf[WINDOW..end])?;
        result
    }
}

struct History<'a, W> {
    out: &'a mut W,
    buf: &'a mut [u8; ROOM],
    pos: usize,
    full: bool,
}
impl<W: Write> History<'_, W> {
    // Keep the preceding window contiguous with the output in progress.
    // Only the logical bytes up to pos can be referenced or flushed.
    fn advance(&mut self, n: usize) -> io::Result<()> {
        self.pos += n;
        if self.pos >= FULL {
            let end = self.pos;
            // Remove the batch from pending output before a fallible write.
            self.pos -= BATCH;
            self.out.write_all(&self.buf[WINDOW..FULL])?;
            self.buf.copy_within(BATCH..end, 0);
            self.full = true;
        }
        Ok(())
    }
}

#[inline(always)]
fn chunk<const N: usize>(buf: &mut [u8; ROOM], from: usize, to: usize) {
    let bytes = *buf[from..].first_chunk::<N>().unwrap();
    *buf[to..].first_chunk_mut::<N>().unwrap() = bytes;
}

// The caller has checked that distance is at most pos. A match is at most
// 258 bytes (§3.2.5), and bytes written past its end are overwritten later.
#[inline(always)]
fn copy(buf: &mut [u8; ROOM], pos: usize, distance: usize, length: usize) {
    let start = pos.wrapping_sub(distance);
    // Reading the chunk before writing it makes a short match correct at
    // any distance that covers its length.
    chunk::<CHUNK>(buf, start, pos);
    if length > distance.min(CHUNK) {
        copy_long(buf, pos, distance, length);
    }
}

fn copy_long(buf: &mut [u8; ROOM], pos: usize, distance: usize, length: usize) {
    let end = pos + length;
    if distance == 1 {
        let byte = buf[pos - 1];
        buf[pos..end].fill(byte);
        return;
    }
    // Overlap repeats the bytes just produced. Double the span between
    // source and destination until a whole chunk fits in it.
    let (mut at, mut gap) = (pos, distance);
    while gap < CHUNK {
        // The bytes past the gap are garbage until the next copy.
        chunk::<CHUNK>(buf, pos - distance, at);
        at += gap;
        gap *= 2;
    }
    while at < end {
        chunk::<CHUNK>(buf, at - gap, at);
        at += CHUNK;
    }
}

// The bit buffer while tokens runs. Only the low six bits of left count,
// so consuming an entry can subtract the whole entry.
struct Word {
    low: u64,
    left: u32,
    at: usize,
}
impl Word {
    // Top up to at least 56 bits without a branch. The bits above left are
    // either clear or already equal to the ones the next word puts there.
    #[inline(always)]
    fn refill(&mut self, span: &[u8]) {
        let next = u64::from_le_bytes(*span[self.at..].first_chunk().unwrap());
        self.low |= next.wrapping_shl(self.left);
        self.at = self.at.wrapping_add(((!self.left & 63) >> 3) as usize);
        self.left |= 56;
    }

    #[inline(always)]
    fn consume(&mut self, entry: u32) {
        self.low = self.low.wrapping_shr(entry);
        self.left = self.left.wrapping_sub(entry);
    }

    // The extra bits that follow an entry's code.
    #[inline(always)]
    fn extra(&self, entry: u32) -> usize {
        ((self.low & !u64::MAX.wrapping_shl(entry)) >> (entry >> 6 & 63)) as usize
    }
}

enum Stop {
    Short,
    End,
    // With the length of a match that reaches before the output.
    Corrupt(usize),
}

// Two refills of up to seven bytes each, then a whole word.
const SPARE: usize = 24;

/// Decode until the block ends or input or output runs short. Returns the
/// new output position and the number of matches.
#[inline(never)]
fn tokens(
    trees: &Trees,
    span: &[u8],
    word: &mut Word,
    buf: &mut [u8; ROOM],
    mut pos: usize,
    limit: usize,
    reach: (usize, usize),
) -> (Stop, usize, u64) {
    let literal = &*trees.literal.entries;
    let distances = &*trees.distance.entries;
    let (oldest, window) = reach;
    let limit = limit.min(FULL);
    let mut bits = Word { ..*word };
    let mut matches = 0u64;
    let last = span.len() - SPARE;
    macro_rules! lookup {
        () => {
            literal[bits.low as usize & ((1 << LITERAL_BITS) - 1)]
        };
    }
    // Store both literal bytes and keep the ones that count.
    macro_rules! put {
        ($entry:expr) => {
            *buf[pos..].first_chunk_mut().unwrap() = (($entry >> 14) as u16).to_le_bytes();
            pos = pos.wrapping_add(($entry >> 12 & 3) as usize);
        };
    }
    // Each pass ends by looking up the next entry in the bits it has left,
    // at least 19. That load need not wait for the one in the refill.
    bits.refill(span);
    let mut ahead = lookup!();
    let stop = loop {
        if pos >= limit || bits.at > last {
            break Stop::Short;
        }
        bits.refill(span);
        let mut entry = ahead;
        // Three first lookups leave 23 bits. A length needs at most 20.
        if entry < SPECIAL {
            put!(entry);
            bits.consume(entry);
            entry = lookup!();
            if entry < SPECIAL {
                put!(entry);
                bits.consume(entry);
                entry = lookup!();
                if entry < SPECIAL {
                    put!(entry);
                    bits.consume(entry);
                    ahead = lookup!();
                    continue;
                }
            }
        }
        if entry < MATCH {
            if entry < END {
                let second =
                    (bits.low >> LITERAL_BITS) as usize & ((1 << trees.literal.second) - 1);
                entry = literal[(entry & 0xffff) as usize + second];
            }
            if entry < SPECIAL {
                put!(entry);
                bits.consume(entry);
                ahead = lookup!();
                continue;
            }
            if entry < MATCH {
                if entry >= INVALID {
                    break Stop::Corrupt(0);
                }
                bits.consume(entry);
                break Stop::End;
            }
        }
        put!(entry);
        let length = 3 + (entry >> 22 & 255) as usize + bits.extra(entry);
        bits.consume(entry);
        // Two literal entries and the longest length leave at least 14 bits.
        let mut entry = distances[bits.low as usize & ((1 << DISTANCE_BITS) - 1)];
        bits.refill(span);
        if entry >= SPECIAL {
            if entry < END {
                let second =
                    (bits.low >> DISTANCE_BITS) as usize & ((1 << trees.distance.second) - 1);
                entry = distances[(entry & 0xffff) as usize + second];
            }
            if entry >= SPECIAL {
                break Stop::Corrupt(0);
            }
        }
        let distance = 1 + (entry >> 12) as usize + bits.extra(entry);
        bits.consume(entry);
        ahead = lookup!();
        if distance > pos.wrapping_sub(oldest) || distance > window {
            break Stop::Corrupt(if distance > window { 0 } else { length });
        }
        copy(buf, pos, distance, length);
        pos = pos.wrapping_add(length);
        matches = matches.wrapping_add(1);
    };
    *word = bits;
    (stop, pos, matches)
}

// Decode one token with the exact number of input bits. Returns true at
// the end of the block.
#[cold]
fn careful(
    bits: &mut Bits<impl BufRead>,
    trees: &Trees,
    history: &mut History<impl Write>,
    window: usize,
    work: &mut Work,
) -> io::Result<bool> {
    work.charge(1)?;
    match bits.symbol(&trees.literal.code)? {
        256 => return Ok(true),
        n @ 0..=255 => {
            history.buf[history.pos] = n as u8;
            history.advance(1)?;
        }
        n @ 257..=285 => {
            let length = LENGTH[n - 257] + bits.take(EXTRA[n - 257])?;
            let d = bits.symbol(&trees.distance.code)?;
            if d > 29 {
                return Err(corrupt());
            }
            let distance = DIST[d] + bits.take(dist_extra(d))?;
            if distance > window {
                return Err(corrupt());
            }
            work.charge(length as u64)?;
            if distance > history.pos - history.oldest() {
                return Err(corrupt());
            }
            copy(history.buf, history.pos, distance, length);
            history.advance(length)?;
        }
        _ => return Err(corrupt()),
    }
    Ok(false)
}

impl<W> History<'_, W> {
    fn oldest(&self) -> usize {
        if self.full {
            0
        } else {
            WINDOW
        }
    }
}

fn compressed(
    bits: &mut Bits<impl BufRead>,
    trees: &Trees,
    history: &mut History<impl Write>,
    window: usize,
    work: &mut Work,
) -> io::Result<()> {
    loop {
        let span = bits.input.fill_buf()?;
        // An output byte costs at most two steps. Leave the last pass
        // before a work limit to the exact path.
        let budget = match work.limit {
            Some(limit) => (limit.saturating_sub(work.steps) / 2).saturating_sub(300),
            None => u64::MAX,
        };
        if span.len() >= SPARE && budget > 0 {
            let mut word = Word {
                low: bits.low,
                left: bits.left,
                at: 0,
            };
            let start = history.pos;
            let limit = start.saturating_add(usize::try_from(budget).unwrap_or(usize::MAX));
            let reach = (history.oldest(), window);
            let (stop, pos, matches) =
                tokens(trees, span, &mut word, history.buf, start, limit, reach);
            // Return the whole bytes after the last token.
            let left = word.left & 63;
            bits.input.consume(word.at - (left / 8) as usize);
            bits.left = left % 8;
            bits.low = word.low & ((1 << bits.left) - 1);
            work.charge((pos - start) as u64 + matches)?;
            history.advance(pos - start)?;
            match stop {
                Stop::Short => (),
                Stop::End => return work.charge(1),
                Stop::Corrupt(length) => {
                    work.charge(1 + length as u64)?;
                    return Err(corrupt());
                }
            }
        }
        if careful(bits, trees, history, window, work)? {
            return Ok(());
        }
    }
}

fn blocks(
    bits: &mut Bits<impl BufRead>,
    history: &mut History<impl Write>,
    dynamic: &mut Option<Trees>,
    window: usize,
    work: &mut Work,
) -> io::Result<()> {
    static FIXED_TREES: std::sync::LazyLock<Trees> = std::sync::LazyLock::new(|| {
        let mut trees = Trees::new();
        trees.literal.literals(&FIXED).expect("fixed literal codes");
        trees
            .distance
            .distances(&[5; 32])
            .expect("fixed distance codes");
        trees
    });
    loop {
        work.charge(1)?;
        let last = bits.take(1)? != 0;
        let kind = bits.take(2)?;
        if kind == 0 {
            bits.low = 0;
            bits.left = 0;
            let [a, b, c, d] = read(bits.input)?;
            let mut n = usize::from(u16::from_le_bytes([a, b]));
            if n ^ usize::from(u16::from_le_bytes([c, d])) != 65535 {
                return Err(corrupt());
            }
            work.charge(n as u64)?;
            while n > 0 {
                let start = history.pos;
                let take = n.min(WINDOW - start % WINDOW);
                bits.input
                    .read_exact(&mut history.buf[start..start + take])?;
                history.advance(take)?;
                n -= take;
            }
        } else if kind == 3 {
            return Err(corrupt());
        } else {
            let trees: &Trees = if kind == 1 {
                &FIXED_TREES
            } else {
                let trees = dynamic.get_or_insert_with(Trees::new);
                trees.read(bits, work)?;
                trees
            };
            compressed(bits, trees, history, window, work)?;
        }
        if last {
            return Ok(());
        }
    }
}
