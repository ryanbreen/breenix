use super::*;
use crate::entropy::{Reverse, Tree};
use std::io::{BufRead, BufReader};

struct Frame {
    tables: [Table; 3],
    offsets: [usize; 3],
    tree: Tree,
    window: usize,
    history: Vec<u8>,
    /// Bytes of the frame before the current block.
    total: u64,
}

/// What a decoder may use.
pub struct Limits<'a> {
    pub window: u64,
    pub dictionary: Option<&'a Dictionary>,
    /// Compare each frame's checksum, when it has one.
    pub check: bool,
}
impl Default for Limits<'_> {
    fn default() -> Self {
        Self {
            window: 128 << 20,
            dictionary: None,
            check: true,
        }
    }
}

impl Frame {
    fn distance(&mut self, off: usize, ll: usize) -> Result<usize> {
        let d = if off > 3 {
            off - 3
        } else {
            let id = off - 1 + usize::from(ll == 0);
            if id < 3 {
                self.offsets[..=id].rotate_right(1);
                return Ok(self.offsets[0]);
            }
            self.offsets[0].checked_sub(1).ok_or_else(invalid)?
        };
        self.offsets.rotate_right(1);
        self.offsets[0] = d;
        Ok(d)
    }

    fn block(&mut self, mut b: &[u8], max: usize) -> Result<()> {
        let start = self.history.len();
        let literals = self.tree.literals(&mut b, max)?;
        let mut lit = &literals[..];
        let h = num(&mut b, 1)?;
        let n = match h {
            0 => {
                check(b.is_empty())?;
                self.history.extend(lit);
                return Ok(());
            }
            1..=127 => h,
            255 => num(&mut b, 2)? + 0x7f00,
            _ => ((h - 128) << 8) + num(&mut b, 1)?,
        };
        check(n <= max / 3)?;
        let modes = num(&mut b, 1)?;
        check(modes & 3 == 0)?;
        for (i, t) in self.tables.iter_mut().enumerate() {
            let limit = [35, 31, 52][i];
            *t = match (modes >> (6 - i * 2)) & 3 {
                0 => Table::predefined(i),
                1 => {
                    let symbol = num(&mut b, 1)?;
                    check(symbol <= limit)?;
                    Table {
                        log: 0,
                        cells: vec![Cell {
                            symbol,
                            ..Cell::default()
                        }],
                    }
                }
                2 => Table::parse(&mut b, if i == 1 { 8 } else { 9 }, limit)?,
                _ => {
                    check(!t.cells.is_empty())?;
                    continue;
                }
            }
        }
        let mut bits = Reverse::new(b)?;
        let mut states = [0; 3];
        for (s, t) in states.iter_mut().zip(&self.tables) {
            *s = bits.get(t.log)?
        }
        for k in 0..n {
            let cells: [Cell; 3] = std::array::from_fn(|i| self.tables[i].cells[states[i]]);
            let [ll, of, ml] = cells.map(|c| c.symbol);
            let off = (1 << of) + bits.get(of)?;
            let len = ML[ml] + bits.get(width(ML, ml))?;
            let count = LL[ll] + bits.get(width(LL, ll))?;
            check(self.history.len() - start + count + len <= max)?;
            self.history.extend_from_slice(take(&mut lit, count)?);
            let dist = self.distance(off, count)?;
            let at = self.history.len();
            // Section 3.1.1.1.3: a dictionary stays within reach until the
            // frame's own data fill the window.
            let done = self.total + (at - start) as u64;
            check(dist != 0 && dist <= at)?;
            check(dist <= self.window || done <= self.window as u64)?;
            if dist >= len {
                self.history.extend_from_within(at - dist..at - dist + len);
            } else {
                for i in at - dist..at - dist + len {
                    self.history.push(self.history[i])
                }
            }
            if k + 1 < n {
                for i in [0, 2, 1] {
                    states[i] = cells[i].base + bits.get(cells[i].bits)?
                }
            }
        }
        check(bits.left == 0 && self.history.len() - start + lit.len() <= max)?;
        self.history.extend(lit);
        Ok(())
    }
}

pub(super) fn read(r: &mut impl Read, n: usize) -> Result<u64> {
    let mut bytes = [0; 8];
    fill(r, &mut bytes[..n])?;
    Ok(u64::from_le_bytes(bytes))
}
fn fill(r: &mut impl Read, bytes: &mut [u8]) -> Result<()> {
    r.read_exact(bytes).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => fault(Fault::Truncated),
        _ => e,
    })
}
pub fn decode(input: impl Read, out: impl Write) -> Result<()> {
    decode_with(input, out, &Limits::default()).map(|_| ())
}

/// Decode every frame, and return the number of bytes written.
pub fn decode_with(input: impl Read, mut out: impl Write, limits: &Limits<'_>) -> Result<u64> {
    let mut sum = 0;
    let mut r = BufReader::new(input);
    let mut any = false;
    while !r.fill_buf()?.is_empty() {
        let first = !any;
        any = true;
        let mut head = Vec::new();
        r.by_ref().take(4).read_to_end(&mut head)?;
        let word = <[u8; 4]>::try_from(&head[..]);
        let magic = word.map_or(0, u32::from_le_bytes);
        if magic >> 4 == 0x184d2a5 {
            let n = read(&mut r, 4)?;
            if io::copy(&mut r.by_ref().take(n), &mut io::sink())? != n {
                return Err(fault(Fault::Truncated));
            }
            continue;
        }
        if magic != MAGIC {
            return Err(fault(match (first, head.len()) {
                (false, _) => Fault::Trailing,
                (_, 4) => Fault::Unsupported,
                _ => Fault::Short,
            }));
        }
        let h = read(&mut r, 1)? as usize;
        let single = h & 32 != 0;
        let mut window = 0u64;
        if !single {
            let x = read(&mut r, 1)? as usize;
            let base = 1024u64 << (x >> 3);
            window = base + (base / 8) * (x as u64 & 7)
        }
        let id = read(&mut r, [0, 1, 2, 4][h & 3])? as u32;
        if id != 0 && limits.dictionary.is_none_or(|d| d.id != id) {
            return Err(fault(Fault::Dictionary));
        }
        let size = [usize::from(single), 2, 4, 8][h >> 6];
        let expected = read(&mut r, size)? + if size == 2 { 256 } else { 0 };
        // Bit 3 is reserved.
        check(h & 8 == 0)?;
        if single {
            window = expected
        }
        if window > limits.window {
            return Err(fault(Fault::Window {
                need: window,
                limit: limits.window,
            }));
        }
        let window = window as usize;
        let mut f = Frame {
            tables: Default::default(),
            tree: Tree::default(),
            offsets: [1, 4, 8],
            window,
            history: Vec::new(),
            total: 0,
        };
        if let Some(d) = limits.dictionary {
            f.tables = d.tables.clone();
            f.tree = d.tree.clone();
            f.offsets = d.offsets;
            f.history = d.content.clone();
        }
        let mut hash = Hash::new();
        let max = window.min(BLOCK);
        let last = loop {
            let header = read(&mut r, 3)? as usize;
            let n = header >> 3;
            check(n <= max)?;
            let start = f.history.len();
            match (header >> 1) & 3 {
                0 => {
                    f.history.resize(start + n, 0);
                    fill(&mut r, &mut f.history[start..])?
                }
                1 => f.history.resize(start + n, read(&mut r, 1)? as u8),
                2 => {
                    let mut data = vec![0; n];
                    fill(&mut r, &mut data)?;
                    f.block(&data, max)?
                }
                _ => return Err(invalid()),
            }
            let chunk = &f.history[start..];
            f.total += chunk.len() as u64;
            check(size == 0 || f.total <= expected)?;
            if h & 4 != 0 && limits.check {
                hash.add(chunk)
            }
            if header & 1 != 0 {
                break start;
            }
            out.write_all(chunk)?;
            if f.history.len() > 2 * window && f.total > window as u64 {
                f.history.drain(..f.history.len() - window);
            }
        };
        check(size == 0 || f.total == expected)?;
        if h & 4 != 0 && read(&mut r, 4)? as u32 != hash.finish() && limits.check {
            return Err(fault(Fault::Checksum));
        }
        // Damage to a frame of one block shows before any of it is written.
        out.write_all(&f.history[last..])?;
        sum += f.total;
    }
    if !any {
        return Err(fault(Fault::Empty));
    }
    out.flush()?;
    Ok(sum)
}
