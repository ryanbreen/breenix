use super::*;
use crate::entropy::{Reverse, Tree};
use std::io::{BufRead, BufReader};

struct Frame {
    tables: [Table; 3],
    offsets: [usize; 3],
    tree: Tree,
    window: usize,
    history: Vec<u8>,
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
            check(dist != 0 && dist <= self.window && dist <= self.history.len())?;
            for _ in 0..len {
                self.history.push(self.history[self.history.len() - dist])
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

fn read(r: &mut impl Read, n: usize) -> Result<u64> {
    let mut bytes = [0; 8];
    r.read_exact(&mut bytes[..n])?;
    Ok(u64::from_le_bytes(bytes))
}
pub fn decode(input: impl Read, mut out: impl Write) -> Result<()> {
    let mut r = BufReader::new(input);
    let mut any = false;
    while !r.fill_buf()?.is_empty() {
        let first = !any;
        any = true;
        let magic = read(&mut r, 4)? as u32;
        if magic >> 4 == 0x184d2a5 {
            let n = read(&mut r, 4)?;
            check(io::copy(&mut r.by_ref().take(n), &mut io::sink())? == n)?;
            continue;
        }
        if first && magic != MAGIC {
            return Err(unsupported());
        }
        check(magic == MAGIC)?;
        let h = read(&mut r, 1)? as usize;
        check(h & 8 == 0)?;
        let single = h & 32 != 0;
        let mut window = 0;
        if !single {
            let x = read(&mut r, 1)? as usize;
            let base = 1024usize << (x >> 3);
            window = base + (base / 8) * (x & 7)
        }
        check(read(&mut r, [0, 1, 2, 4][h & 3])? == 0)?;
        let size = [usize::from(single), 2, 4, 8][h >> 6];
        let expected = read(&mut r, size)? + if size == 2 { 256 } else { 0 };
        if single {
            window = expected as usize
        }
        check(window <= 128 << 20)?;
        let mut f = Frame {
            tables: Default::default(),
            tree: Tree::default(),
            offsets: [1, 4, 8],
            window,
            history: Vec::new(),
        };
        let mut total = 0u64;
        let mut hash = Hash::new();
        let max = window.min(BLOCK);
        loop {
            let header = read(&mut r, 3)? as usize;
            let n = header >> 3;
            check(n <= max)?;
            let start = f.history.len();
            match (header >> 1) & 3 {
                0 => {
                    f.history.resize(start + n, 0);
                    r.read_exact(&mut f.history[start..])?
                }
                1 => f.history.resize(start + n, read(&mut r, 1)? as u8),
                2 => {
                    let mut data = vec![0; n];
                    r.read_exact(&mut data)?;
                    f.block(&data, max)?
                }
                _ => return Err(invalid()),
            }
            let chunk = &f.history[start..];
            total += chunk.len() as u64;
            check(size == 0 || total <= expected)?;
            if h & 4 != 0 {
                hash.add(chunk)
            }
            out.write_all(chunk)?;
            if header & 1 != 0 {
                break;
            }
            if f.history.len() > 2 * window {
                f.history.drain(..f.history.len() - window);
            }
        }
        check(size == 0 || total == expected)?;
        if h & 4 != 0 {
            check(read(&mut r, 4)? as u32 == hash.finish())?
        }
    }
    check(any)?;
    out.flush()
}
