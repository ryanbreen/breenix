use super::{promote, BLOCK, END, GROUP, MAX_BITS, SYMBOLS, TABLES, UNIT};
use bu_crc::crc32_bzip2;
use std::io::{self, BufRead, BufReader, Read, Write};

#[derive(Debug)]
pub enum DecodeError {
    Io(io::Error),
    Magic,
    Truncated,
    Corrupt,
    Randomised,
    Limit,
}
use DecodeError::*;
type Result<T> = std::result::Result<T, DecodeError>;
impl From<io::Error> for DecodeError {
    fn from(e: io::Error) -> Self {
        Io(e)
    }
}

/// Charge input octets (including table deltas), decoded symbols, BWT
/// rows, and expanded bytes. Concatenated members share the budget.
pub struct Meter {
    limit: u64,
    pub steps: u64,
}
impl Default for Meter {
    fn default() -> Self {
        Self::limited(u64::MAX)
    }
}
impl Meter {
    pub fn limited(limit: u64) -> Self {
        Self { limit, steps: 0 }
    }
    fn charge(&mut self, n: usize) -> Result<()> {
        self.steps = self.steps.saturating_add(n as u64);
        if self.steps > self.limit {
            return Err(Limit);
        }
        Ok(())
    }
}

// §2.1. Unread bits occupy the low end, oldest first. Only Huffman
// lookahead inside a block reads beyond the next byte boundary.
struct Bits<'a, R> {
    input: BufReader<R>,
    bits: u64,
    left: u32,
    meter: &'a mut Meter,
}
impl<R: Read> Bits<'_, R> {
    fn peek(&mut self, n: u32) -> Result<u32> {
        while self.left < n {
            let bytes = self.input.fill_buf()?;
            self.meter.charge(1)?;
            let b = *bytes.first().ok_or(Truncated)?;
            self.bits = (self.bits << 8) | u64::from(b);
            self.left += 8;
            self.input.consume(1);
        }
        Ok(((self.bits >> (self.left - n)) & ((1u64 << n) - 1)) as u32)
    }
    fn take(&mut self, n: u32) -> Result<u32> {
        let x = self.peek(n)?;
        self.left -= n;
        Ok(x)
    }
    fn alphabet(&mut self) -> Result<Vec<u8>> {
        // §2.2.3.2.1. High bits precede low bits at both levels.
        let groups = self.take(16)?;
        let mut stack = Vec::with_capacity(256);
        for i in 0..16 {
            if groups & (0x8000 >> i) == 0 {
                continue;
            }
            let flags = self.take(16)?;
            for j in 0..16 {
                if flags & (0x8000 >> j) != 0 {
                    stack.push(i * 16 + j);
                }
            }
        }
        if stack.is_empty() {
            return Err(Corrupt);
        }
        Ok(stack)
    }
    fn selectors(&mut self, count: usize) -> Result<Vec<u8>> {
        // §2.2.3.2.2. Read even unused selectors. The wire's 15 bits
        // bound storage independently of the number of decoded groups.
        let n = self.take(15)?;
        let mut order = [0, 1, 2, 3, 4, 5];
        let mut selectors = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let mut rank = 0;
            while self.take(1)? != 0 {
                rank += 1;
                if rank >= count {
                    return Err(Corrupt);
                }
            }
            selectors.push(promote(&mut order, rank));
        }
        Ok(selectors)
    }
    fn table(&mut self, symbols: usize) -> Result<Table> {
        // §2.2.3.2.3. Check each intermediate length, including the start.
        let mut length = self.take(5)? as usize;
        let mut lengths = [0; SYMBOLS];
        let mut counts = [0u32; MAX_BITS + 1];
        for item in &mut lengths[..symbols] {
            loop {
                if !(1..=MAX_BITS).contains(&length) {
                    return Err(Corrupt);
                }
                if self.take(1)? == 0 {
                    break;
                }
                if self.take(1)? == 0 {
                    length += 1
                } else {
                    length -= 1
                }
            }
            *item = length;
            counts[length] += 1;
        }
        // RFC 1951 §3.2.2. A short prefix resolves common codes in
        // one lookup. Store longer codes by length and canonical order.
        let mut table = Table {
            fast: [(0, 0); 1 << FAST],
            first: [0; MAX_BITS + 1],
            offset: [0; MAX_BITS + 2],
            order: Vec::with_capacity(symbols),
        };
        let mut code = 0;
        for (len, &count) in counts.iter().enumerate().skip(1) {
            code <<= 1;
            if code + count > 1 << len {
                return Err(Corrupt);
            }
            table.first[len] = code;
            table.offset[len] = table.order.len();
            for (symbol, &width) in lengths.iter().enumerate() {
                if width != len {
                    continue;
                }
                if len <= FAST {
                    let k = FAST - len;
                    table.fast[(code as usize) << k..((code + 1) as usize) << k]
                        .fill((symbol as u16, len as u8));
                }
                table.order.push(symbol as u16);
                code += 1;
            }
        }
        table.offset[MAX_BITS + 1] = symbols;
        Ok(table)
    }
    fn block<T: From<u8> + Clone>(&mut self, limit: usize, rows: &mut Vec<T>) -> Result<()> {
        let stack = self.alphabet()?;
        let mut dictionary = super::mtf::Dictionary::new(&stack);
        let eob = stack.len() + 1;
        let count = self.take(3)? as usize;
        if !(2..=TABLES).contains(&count) {
            return Err(Corrupt);
        }
        let selectors = self.selectors(count)?;
        let mut tables = Vec::with_capacity(count);
        for _ in 0..count {
            tables.push(self.table(eob + 1)?);
        }
        rows.clear();
        rows.reserve_exact(limit);
        let mut place = 1;
        for index in selectors {
            let table = &tables[index as usize];
            for _ in 0..GROUP {
                self.meter.charge(1)?;
                let sym = table.read(self)?;
                if sym == eob {
                    return Ok(());
                }
                // §2.2.1.4. Charge and append each little-endian
                // bijective digit immediately. place <= 2 * limit.
                let (value, n) = if sym < 2 {
                    let n = (sym + 1) * place;
                    place *= 2;
                    (dictionary.front(), n)
                } else {
                    place = 1;
                    (dictionary.decode(sym - 1), 1)
                };
                if n > limit - rows.len() {
                    return Err(Corrupt);
                }
                self.meter.charge(n)?;
                rows.resize(rows.len() + n, T::from(value));
            }
        }
        Err(Corrupt)
    }
}

// Local lookup width. Even the last code is followed by a 48-bit marker.
const FAST: usize = 10;
struct Table {
    fast: [(u16, u8); 1 << FAST],
    first: [u32; MAX_BITS + 1],
    offset: [usize; MAX_BITS + 2],
    order: Vec<u16>,
}
impl Table {
    // Keep the short-code lookup inside the symbol loop. Use only
    // buffered bytes here and leave refills and EOF to the bit reader.
    #[inline(always)]
    fn read<R: Read>(&self, bits: &mut Bits<'_, R>) -> Result<usize> {
        let width = FAST as u32;
        let prefix = if bits.left + 8 >= width && !bits.input.buffer().is_empty() {
            if bits.left < width {
                bits.meter.charge(1)?;
                bits.bits = (bits.bits << 8) | u64::from(bits.input.buffer()[0]);
                bits.left += 8;
                bits.input.consume(1);
            }
            ((bits.bits >> (bits.left - width)) & ((1 << FAST) - 1)) as u32
        } else {
            bits.peek(width)?
        };
        let (sym, len) = self.fast[prefix as usize];
        if len != 0 {
            bits.left -= u32::from(len);
            return Ok(sym as usize);
        }
        self.long(bits, prefix)
    }

    fn long<R: Read>(&self, bits: &mut Bits<'_, R>, prefix: u32) -> Result<usize> {
        bits.left -= FAST as u32;
        let mut code = prefix;
        for n in FAST + 1..=MAX_BITS {
            code = code * 2 + bits.take(1)?;
            if let Some(rank) = code.checked_sub(self.first[n]) {
                let pos = self.offset[n] + rank as usize;
                if pos < self.offset[n + 1] {
                    return Ok(self.order[pos] as usize);
                }
            }
        }
        Err(Corrupt)
    }
}

fn starts(bytes: impl Iterator<Item = u8>) -> [usize; 256] {
    let mut next = [0usize; 256];
    for byte in bytes {
        next[byte as usize] += 1
    }
    let mut sum = 0;
    for n in &mut next {
        let size = *n;
        *n = sum;
        sum += size;
    }
    next
}

fn expand(rows: &mut [u32], origin: usize, out: &mut impl Write, meter: &mut Meter) -> Result<u32> {
    if origin >= rows.len() {
        return Err(Corrupt);
    }
    // §2.2.1.2. Stable counting sort matches occurrences in the first
    // column to those in the last. Keep both the byte and its successor
    // in one word. Even level 9 uses fewer than 24 bits per row number.
    let mut next = starts(rows.iter().map(|&x| x as u8));
    for i in 0..rows.len() {
        let pos = &mut next[rows[i] as u8 as usize];
        rows[*pos] |= (i as u32) << 8;
        *pos += 1;
    }
    let mut row = rows[origin];
    runs(
        (0..rows.len()).map(|_| {
            row = rows[(row >> 8) as usize];
            row as u8
        }),
        out,
        meter,
    )
}

// bzip2 manual §2.4, -s. Store just a 20-bit permutation (900,000
// rows fit), with the upper nibbles of adjacent entries sharing a byte.
struct Packed<'a> {
    low: &'a mut [u16],
    high: Vec<u8>,
}
impl Packed<'_> {
    fn get(&self, i: usize) -> usize {
        let nibble = (self.high[i / 2] >> ((i % 2) * 4)) & 15;
        usize::from(self.low[i]) | (usize::from(nibble) << 16)
    }
    fn set(&mut self, i: usize, n: usize) {
        self.low[i] = n as u16;
        let shift = (i % 2) * 4;
        let slot = &mut self.high[i / 2];
        *slot = (*slot & !(15 << shift)) | (((n >> 16) as u8) << shift);
    }
}
fn compact(
    rows: &mut [u16],
    origin: usize,
    out: &mut impl Write,
    meter: &mut Meter,
) -> Result<u32> {
    let n = rows.len();
    if origin >= n {
        return Err(Corrupt);
    }
    let mut ends = starts(rows.iter().map(|&x| x as u8));
    let mut links = Packed {
        low: rows,
        high: vec![0; n.div_ceil(2)],
    };
    // Write the inverse mapping in place, consuming each byte before
    // overwriting it. Reverse only the cycle containing the origin.
    for i in 0..n {
        let pos = &mut ends[links.low[i] as usize];
        links.set(i, *pos);
        *pos += 1;
    }
    let mut prev = origin;
    let mut row = links.get(origin);
    while row != origin {
        let next = links.get(row);
        links.set(row, prev);
        prev = row;
        row = next;
    }
    links.set(origin, prev);
    // The sorted first column is implicit in the cumulative counts.
    runs(
        (0..n).map(|_| {
            let byte = ends.partition_point(|&end| end <= row);
            row = links.get(row);
            byte as u8
        }),
        out,
        meter,
    )
}

fn runs(bytes: impl Iterator<Item = u8>, out: &mut impl Write, meter: &mut Meter) -> Result<u32> {
    // §2.2.1.1. The count after four equal bytes may be 255.
    // Stream to a fixed scratch buffer rather than allocating the expansion.
    let mut buffer = [0u8; 16384];
    let (mut used, mut crc) = (0, 0);
    let (mut last, mut run) = (0, 0);
    for b in bytes {
        let n = if run == 4 {
            run = 0;
            b as usize
        } else {
            run = if b == last { run + 1 } else { 1 };
            last = b;
            1
        };
        meter.charge(n)?;
        if used + n > buffer.len() {
            crc = crc32_bzip2(crc, &buffer[..used]);
            out.write_all(&buffer[..used])?;
            used = 0;
        }
        buffer[used..used + n].fill(last);
        used += n;
    }
    if run == 4 {
        return Err(Corrupt);
    }
    out.write_all(&buffer[..used])?;
    Ok(crc32_bzip2(crc, &buffer[..used]))
}

/// Decode concatenated members. Returns true for trailing non-member data.
/// The largest allocation is one 900,000-entry u32 row array.
pub fn decode(input: impl Read, out: impl Write, meter: &mut Meter) -> Result<bool> {
    members(input, out, meter, expand, &mut |_, _, _| {})
}

/// Decode with 2.5 bytes per BWT row, trading speed for space.
pub fn decode_small(input: impl Read, out: impl Write, meter: &mut Meter) -> Result<bool> {
    members(input, out, meter, compact, &mut |_, _, _| {})
}

/// Report the stored and computed CRC at each block and member end.
/// A missing block number denotes the member trailer (§2.2.4).
pub fn decode_observed(
    input: impl Read,
    out: impl Write,
    meter: &mut Meter,
    small: bool,
    mut report: impl FnMut(Option<u64>, u32, u32),
) -> Result<bool> {
    if small {
        members(input, out, meter, compact, &mut report)
    } else {
        members(input, out, meter, expand, &mut report)
    }
}

fn members<T: From<u8> + Clone, W: Write>(
    input: impl Read,
    mut out: W,
    meter: &mut Meter,
    unpack: impl Fn(&mut [T], usize, &mut W, &mut Meter) -> Result<u32>,
    report: &mut dyn FnMut(Option<u64>, u32, u32),
) -> Result<bool> {
    let mut bits = Bits {
        input: BufReader::new(input),
        bits: 0,
        left: 0,
        meter,
    };
    let mut rows = Vec::new();
    let mut first = true;
    loop {
        if !first && bits.input.fill_buf()?.is_empty() {
            return Ok(false);
        }
        for expected in b"BZh" {
            if bits.take(8)? != u32::from(*expected) {
                return if first { Err(Magic) } else { Ok(true) };
            }
        }
        let level = bits.take(8)? as u8;
        if !(b'1'..=b'9').contains(&level) {
            return if first { Err(Magic) } else { Ok(true) };
        }
        let limit = usize::from(level - b'0') * UNIT;
        let mut combined = 0u32;
        let mut number = 0u64;
        loop {
            let marker = (u64::from(bits.take(24)?) << 24) | u64::from(bits.take(24)?);
            let crc = bits.take(32)?;
            match marker {
                END => {
                    report(None, crc, combined);
                    if crc != combined {
                        return Err(Corrupt);
                    }
                    bits.left = 0;
                    first = false;
                    break;
                }
                BLOCK => {
                    if bits.take(1)? != 0 {
                        return Err(Randomised);
                    }
                    let origin = bits.take(24)? as usize;
                    if origin >= limit {
                        return Err(Corrupt);
                    }
                    bits.block(limit, &mut rows)?;
                    let actual = unpack(&mut rows, origin, &mut out, bits.meter)?;
                    number += 1;
                    report(Some(number), crc, actual);
                    if actual != crc {
                        return Err(Corrupt);
                    }
                    combined = combined.rotate_left(1) ^ crc;
                }
                _ => return Err(Corrupt),
            }
        }
    }
}
