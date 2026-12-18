use super::*;

// Borrow whole bytes from fill_buf until we know how many the block used.
// A trailer, a stored block, or another member may follow the last code.
struct Bits<'a, R> {
    input: &'a mut R,
    low: u64,
    left: u8,
    ahead: u8,
}
impl<R: BufRead> Bits<'_, R> {
    fn commit(&mut self) {
        if self.ahead != 0 {
            self.input.consume(usize::from(self.ahead - self.left / 8));
            self.ahead = 0;
            self.left %= 8;
            self.low &= (1 << self.left) - 1;
        }
    }

    fn refill(&mut self) -> io::Result<()> {
        self.commit();
        let buf = self.input.fill_buf()?;
        if let Some(word) = buf.first_chunk::<8>() {
            // Seven bytes leave room for the previous partial byte.
            self.low |= (u64::from_le_bytes(*word) & 0x00ff_ffff_ffff_ffff) << self.left;
            self.left += 56;
            self.ahead = 7;
        } else {
            for &byte in buf {
                self.low |= u64::from(byte) << self.left;
                self.left += 8;
                self.ahead += 1;
            }
        }
        Ok(())
    }

    // A field, or the code itself, needs bits past this short buffer.
    fn extend(&mut self) -> io::Result<()> {
        self.input.consume(self.ahead.into());
        self.ahead = 0;
        self.low |= u64::from(read::<1>(self.input)?[0]) << self.left;
        self.left += 8;
        Ok(())
    }

    #[inline(always)]
    fn take(&mut self, n: u8) -> io::Result<usize> {
        if self.left < n {
            self.refill()?;
            while self.left < n {
                self.extend()?;
            }
        }
        let value = self.low & ((1 << n) - 1);
        self.low >>= n;
        self.left -= n;
        Ok(value as usize)
    }
}

// RFC 1951 §§3.2.2 and 3.2.5. Above the four-bit code length, a match
// stores a flag, three extra-bit count bits, and the base length minus 3.
// Other codes, including reserved symbols 286 and 287, stay literal.
// A length of 0 marks an invalid prefix.
const MATCH: usize = 1 << 11;

struct Tree {
    table: Vec<u16>,
    width: u8,
}
#[derive(Clone, Copy)]
enum Alphabet {
    Lengths,
    Literals,
    Distances,
}
impl Tree {
    fn new(lengths: &[u8], alphabet: Alphabet) -> io::Result<Self> {
        let codes = canonical(lengths, matches!(alphabet, Alphabet::Lengths))?;
        let width = lengths.iter().copied().max().unwrap_or(0);
        let mut table = vec![0; 1 << width];
        for (symbol, (&len, code)) in lengths.iter().zip(codes).enumerate() {
            if len == 0 {
                continue;
            }
            let value = match (alphabet, symbol) {
                // Distance minus one is a two-bit prefix followed by
                // the extra bits. Reserve MATCH for invalid codes 30 and 31.
                (Alphabet::Distances, 0..=29) => {
                    let extra = usize::from(dist_extra(symbol));
                    (((DIST[symbol] - 1) >> extra) << 4) | extra
                }
                (Alphabet::Distances, _) => MATCH,
                (Alphabet::Literals, 257..=285) => {
                    let i = symbol - 257;
                    MATCH | (usize::from(EXTRA[i]) << 8) | (LENGTH[i] - 3)
                }
                _ => symbol,
            };
            let entry = (value as u16) << 4 | u16::from(len);
            for slot in table.iter_mut().skip(code as usize).step_by(1 << len) {
                *slot = entry;
            }
        }
        Ok(Self { table, width })
    }

    #[inline(always)]
    fn symbol(&self, bits: &mut Bits<impl BufRead>) -> io::Result<usize> {
        if bits.left < self.width {
            bits.refill()?;
        }
        loop {
            let entry = self.table[(bits.low as usize) & (self.table.len() - 1)];
            let len = (entry & 15) as u8;
            if len != 0 && len <= bits.left {
                bits.low >>= len;
                bits.left -= len;
                return Ok((entry >> 4) as usize);
            }
            if bits.left >= self.width {
                return Err(corrupt());
            }
            // Only extend if the actual code needs it. A short end code
            // can be valid even when fewer than width bits remain.
            bits.extend()?;
        }
    }
}

fn dynamic(bits: &mut Bits<impl BufRead>, work: &mut Work) -> io::Result<(Tree, Tree)> {
    let nl = 257 + bits.take(5)?;
    let nd = 1 + bits.take(5)?;
    let nc = 4 + bits.take(4)?;
    if nl > 286 {
        return Err(corrupt());
    }
    let mut lengths = [0; 19];
    for &index in &ORDER[..nc] {
        lengths[index] = bits.take(3)? as u8;
    }
    let tree = Tree::new(&lengths, Alphabet::Lengths)?;
    let mut alphabet = Vec::with_capacity(nl + nd);
    while alphabet.len() < nl + nd {
        work.charge(1)?;
        let (value, count) = match tree.symbol(bits)? {
            16 => (*alphabet.last().ok_or_else(corrupt)?, 3 + bits.take(2)?),
            17 => (0, 3 + bits.take(3)?),
            18 => (0, 11 + bits.take(7)?),
            n => (n as u8, 1),
        };
        if alphabet.len() + count > nl + nd {
            return Err(corrupt());
        }
        alphabet.resize(alphabet.len() + count, value);
    }
    if alphabet[256] == 0 {
        return Err(corrupt());
    }
    Ok((
        Tree::new(&alphabet[..nl], Alphabet::Literals)?,
        Tree::new(&alphabet[nl..], Alphabet::Distances)?,
    ))
}

// Batch four windows per write, retaining just the most recent one.
const BATCH: usize = 4 * WINDOW;
const END: usize = WINDOW + BATCH;

struct History<'a, W> {
    out: &'a mut W,
    buf: Vec<u8>,
    pos: usize,
    full: bool,
}
impl<W: Write> History<'_, W> {
    // Keep the preceding window contiguous with the output in progress.
    // Only the logical bytes up to pos can be referenced or flushed.
    #[inline]
    fn advance(&mut self, n: usize) -> io::Result<()> {
        self.pos += n;
        if self.pos >= END {
            self.flush_batch()?;
        }
        Ok(())
    }

    #[cold]
    fn flush_batch(&mut self) -> io::Result<()> {
        let end = self.pos;
        // Remove the batch from pending output before a fallible write.
        self.pos -= BATCH;
        self.out.write_all(&self.buf[WINDOW..END])?;
        self.buf.copy_within(BATCH..end, 0);
        self.full = true;
        Ok(())
    }

    #[inline(always)]
    fn copy(&mut self, distance: usize, length: usize) -> io::Result<()> {
        if !self.full && distance > self.pos - WINDOW {
            return Err(corrupt());
        }
        let start = self.pos - distance;
        // A match is at most 258 bytes (§3.2.5). The spare tail lets a
        // short match use a fixed-width copy even across a flush boundary.
        if length <= 16 && distance >= length {
            // The unused suffix can overlap the destination. Read the
            // entire source before writing, and advance only by length.
            let bytes = *self.buf[start..].first_chunk::<16>().unwrap();
            *self.buf[self.pos..].first_chunk_mut::<16>().unwrap() = bytes;
        } else if length <= 32 && distance >= 16 {
            for offset in [0, 16] {
                let bytes = *self.buf[start + offset..].first_chunk::<16>().unwrap();
                *self.buf[self.pos + offset..]
                    .first_chunk_mut::<16>()
                    .unwrap() = bytes;
            }
        } else {
            self.copy_variable(start, distance, length);
        }
        self.advance(length)
    }

    fn copy_variable(&mut self, start: usize, distance: usize, length: usize) {
        if length <= distance {
            self.buf.copy_within(start..start + length, self.pos);
        } else if distance == 1 {
            let byte = self.buf[start];
            self.buf[self.pos..self.pos + length].fill(byte);
        } else {
            // Overlap repeats the bytes just produced. Double the available
            // prefix each time, keeping each individual copy disjoint.
            let mut copied = 0;
            while copied < length {
                let n = (length - copied).min(distance + copied);
                self.buf.copy_within(start..start + n, self.pos + copied);
                copied += n;
            }
        }
    }
}

trait Codes {
    fn code(&mut self, tree: &Tree) -> io::Result<usize>;
    fn extra(&mut self, count: u8) -> io::Result<usize>;
}

impl<R: BufRead> Codes for Bits<'_, R> {
    fn code(&mut self, tree: &Tree) -> io::Result<usize> {
        tree.symbol(self)
    }
    fn extra(&mut self, count: u8) -> io::Result<usize> {
        self.take(count)
    }
}

// A complete token fits in the low bits, so no field needs a refill.
struct Word {
    low: u64,
    left: u8,
}

impl Codes for Word {
    fn code(&mut self, tree: &Tree) -> io::Result<usize> {
        let entry = tree.table[self.low as usize & (tree.table.len() - 1)];
        let len = (entry & 15) as u8;
        if len == 0 {
            return Err(corrupt());
        }
        self.low >>= len;
        self.left -= len;
        Ok((entry >> 4) as usize)
    }
    fn extra(&mut self, count: u8) -> io::Result<usize> {
        let value = self.low & ((1 << count) - 1);
        self.low >>= count;
        self.left -= count;
        Ok(value as usize)
    }
}

#[inline(always)]
fn step(
    bits: &mut impl Codes,
    literal: &Tree,
    dist: &Tree,
    history: &mut History<impl Write>,
    window: usize,
    work: &mut Work,
) -> io::Result<bool> {
    work.charge(1)?;
    match bits.code(literal)? {
        256 => return Ok(true),
        n @ 0..=255 => {
            history.buf[history.pos] = n as u8;
            history.advance(1)?;
        }
        n @ MATCH.. => {
            let length = 3 + (n & 255) + bits.extra((n >> 8) as u8 & 7)?;
            let d = bits.code(dist)?;
            if d == MATCH {
                return Err(corrupt());
            }
            let extra = (d & 15) as u8;
            let distance = 1 + (((d >> 4) << extra) | bits.extra(extra)?);
            if distance > window {
                return Err(corrupt());
            }
            work.charge(length as u64)?;
            history.copy(distance, length)?;
        }
        _ => return Err(corrupt()),
    }
    Ok(false)
}

// Keep token decoding in this crate's speed-optimized profile. Dynamic
// dispatch is confined to input refills and output flushes.
pub(super) fn inflate(
    mut input: &mut dyn BufRead,
    mut out: &mut dyn Write,
    window: usize,
    work: &mut Work,
) -> io::Result<()> {
    let mut bits = Bits {
        input: &mut input,
        low: 0,
        left: 0,
        ahead: 0,
    };
    let mut history = History {
        out: &mut out,
        buf: vec![0; END + 258],
        pos: WINDOW,
        full: false,
    };
    let result = blocks(&mut bits, &mut history, window, work);
    // On a malformed stream, preserve the original 32 KiB output boundary.
    let end = if result.is_ok() {
        history.pos
    } else {
        history.pos / WINDOW * WINDOW
    };
    history.out.write_all(&history.buf[WINDOW..end])?;
    result
}

fn blocks(
    bits: &mut Bits<impl BufRead>,
    history: &mut History<impl Write>,
    window: usize,
    work: &mut Work,
) -> io::Result<()> {
    let mut fixed = None;
    loop {
        work.charge(1)?;
        let last = bits.take(1)? != 0;
        let kind = bits.take(2)?;
        if kind == 0 {
            bits.commit();
            bits.low = 0;
            bits.left = 0;
            let mut n = bits.take(16)?;
            if n ^ bits.take(16)? != 65535 {
                return Err(corrupt());
            }
            work.charge(n as u64)?;
            bits.commit();
            while n > 0 {
                let start = history.pos;
                let take = n.min(WINDOW - start % WINDOW);
                bits.input
                    .read_exact(&mut history.buf[start..start + take])?;
                history.advance(take)?;
                n -= take;
            }
        } else {
            let trees;
            let (literal, dist) = match kind {
                1 => {
                    if fixed.is_none() {
                        fixed = Some((
                            Tree::new(&FIXED, Alphabet::Literals)?,
                            Tree::new(&[5; 32], Alphabet::Distances)?,
                        ));
                    }
                    fixed.as_ref().ok_or_else(corrupt)?
                }
                2 => {
                    trees = dynamic(bits, work)?;
                    &trees
                }
                _ => return Err(corrupt()),
            };
            loop {
                // Borrow a contiguous span only when the next lookup would
                // refill anyway. A short final code may need no more input.
                if bits.left < literal.width {
                    bits.commit();
                    let mut span = bits.input.fill_buf()?;
                    let available = span.len();
                    let mut word = Word {
                        low: bits.low,
                        left: bits.left,
                    };
                    let mut done = false;
                    while let Some(next) = span.first_chunk::<8>() {
                        // A whole match takes at most 15 + 5 + 15 + 13 bits.
                        // Reload whole bytes without dropping a partial byte.
                        if word.left < 48 {
                            word.low |= u64::from_le_bytes(*next) << word.left;
                            let n = (63 - word.left) / 8;
                            word.left += 8 * n;
                            span = &span[usize::from(n)..];
                        }
                        if step(&mut word, literal, dist, history, window, work)? {
                            done = true;
                            break;
                        }
                    }
                    // Return any whole bytes after the last token, including
                    // a possible trailer or the next block's stored payload.
                    let used = available - span.len() - usize::from(word.left / 8);
                    bits.input.consume(used);
                    bits.left = word.left % 8;
                    bits.low = word.low & ((1 << bits.left) - 1);
                    if done {
                        break;
                    }
                }
                if step(bits, literal, dist, history, window, work)? {
                    break;
                }
            }
        }
        if last {
            bits.commit();
            return Ok(());
        }
    }
}
