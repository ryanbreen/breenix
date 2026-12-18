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

// RFC 1951 §3.2.2. Each entry packs the symbol and its four-bit length.
// A length of 0 marks an invalid prefix.
struct Tree {
    table: Vec<u16>,
    width: u8,
}
impl Tree {
    fn new(lengths: &[u8], complete: bool) -> io::Result<Self> {
        let codes = canonical(lengths, complete)?;
        let width = lengths.iter().copied().max().unwrap_or(0);
        let mut table = vec![0; 1 << width];
        for (symbol, (&len, code)) in lengths.iter().zip(codes).enumerate() {
            if len == 0 {
                continue;
            }
            let entry = (symbol as u16) << 4 | u16::from(len);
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
    let tree = Tree::new(&lengths, true)?;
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
        Tree::new(&alphabet[..nl], false)?,
        Tree::new(&alphabet[nl..], false)?,
    ))
}

struct History<'a, W> {
    out: &'a mut W,
    buf: Vec<u8>,
    pos: usize,
    full: bool,
}
impl<W: Write> History<'_, W> {
    fn advance(&mut self, n: usize) -> io::Result<()> {
        self.pos += n;
        if self.pos == WINDOW {
            self.out.write_all(&self.buf)?;
            self.pos = 0;
            self.full = true;
        }
        Ok(())
    }
    fn copy(&mut self, distance: usize, mut length: usize) -> io::Result<()> {
        if !self.full && distance > self.pos {
            return Err(corrupt());
        }
        // Overlapping matches repeat the bytes just written (§3.2.5).
        while length > 0 {
            let start = (self.pos + WINDOW - distance) % WINDOW;
            let n = length.min(WINDOW - self.pos).min(WINDOW - start);
            if distance == 1 {
                let value = self.buf[start];
                self.buf[self.pos..self.pos + n].fill(value);
            } else if n <= distance {
                self.buf.copy_within(start..start + n, self.pos);
            } else {
                for i in 0..n {
                    self.buf[self.pos + i] = self.buf[start + i];
                }
            }
            self.advance(n)?;
            length -= n;
        }
        Ok(())
    }
}

pub(super) fn inflate(
    input: &mut impl BufRead,
    out: &mut impl Write,
    window: usize,
    work: &mut Work,
) -> io::Result<()> {
    let mut bits = Bits {
        input,
        low: 0,
        left: 0,
        ahead: 0,
    };
    let mut history = History {
        out,
        buf: vec![0; WINDOW],
        pos: 0,
        full: false,
    };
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
                let take = n.min(WINDOW - start);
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
                        fixed = Some((Tree::new(&FIXED, false)?, Tree::new(&[5; 32], false)?));
                    }
                    fixed.as_ref().ok_or_else(corrupt)?
                }
                2 => {
                    trees = dynamic(&mut bits, work)?;
                    &trees
                }
                _ => return Err(corrupt()),
            };
            loop {
                work.charge(1)?;
                match literal.symbol(&mut bits)? {
                    256 => break,
                    n @ 0..=255 => {
                        history.buf[history.pos] = n as u8;
                        history.advance(1)?;
                    }
                    n @ 257..=285 => {
                        let i = n - 257;
                        let length = LENGTH[i] + bits.take(EXTRA[i])?;
                        let d = dist.symbol(&mut bits)?;
                        let distance =
                            *DIST.get(d).ok_or_else(corrupt)? + bits.take(dist_extra(d))?;
                        if distance > window {
                            return Err(corrupt());
                        }
                        work.charge(length as u64)?;
                        history.copy(distance, length)?;
                    }
                    _ => return Err(corrupt()),
                }
            }
        }
        if last {
            bits.commit();
            return history.out.write_all(&history.buf[..history.pos]);
        }
    }
}
