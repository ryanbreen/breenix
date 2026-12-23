//! RFC 8878 sections 4.1 and 4.2.
use super::*;

fn bits(data: &[u8], p: usize, n: usize) -> Result<usize> {
    // No field is longer than 32 bits, so 8 bytes hold it at any offset.
    check(p + n <= data.len() * 8 && n <= 32)?;
    let mut bytes = [0; 8];
    let rest = &data[p / 8..];
    let len = rest.len().min(8);
    bytes[..len].copy_from_slice(&rest[..len]);
    Ok((u64::from_le_bytes(bytes) >> (p % 8) & ((1 << n) - 1)) as usize)
}
pub(super) struct Reverse<'a> {
    data: &'a [u8],
    pub left: usize,
}
impl<'a> Reverse<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self> {
        let last = *data.last().ok_or_else(invalid)?;
        check(last != 0)?;
        Ok(Self {
            data,
            left: (data.len() - 1) * 8 + last.ilog2() as usize,
        })
    }
    pub fn get(&mut self, n: usize) -> Result<usize> {
        self.left = self.left.checked_sub(n).ok_or_else(invalid)?;
        bits(self.data, self.left, n)
    }
}
impl Table {
    pub(super) fn parse(b: &mut &[u8], max_log: usize, max_sym: usize) -> Result<Self> {
        let log = bits(b, 0, 4)? + 5;
        check(log <= max_log)?;
        let mut pos = 4;
        let mut counts = Vec::new();
        let mut remaining = 1usize << log;
        while remaining != 0 {
            check(counts.len() <= max_sym)?;
            // A truncated binary code represents -1 through remaining.
            let n = (remaining + 1).ilog2() as usize;
            let cut = (2 << n) - (remaining + 2);
            let mut v = bits(b, pos, n)?;
            pos += n;
            if v >= cut {
                if bits(b, pos, 1)? != 0 {
                    v += (1 << n) - cut
                }
                pos += 1
            }
            let count = v as i32 - 1;
            remaining = remaining
                .checked_sub(count.unsigned_abs() as usize)
                .ok_or_else(invalid)?;
            counts.push(count);
            if count == 0 {
                loop {
                    let run = bits(b, pos, 2)?;
                    pos += 2;
                    counts.resize(counts.len() + run, 0);
                    check(counts.len() <= max_sym)?;
                    if run < 3 {
                        break;
                    }
                }
            }
        }
        take(b, pos.div_ceil(8))?;
        Ok(Self::build(&counts, log))
    }
}

fn weights(b: &mut &[u8]) -> Result<Vec<usize>> {
    let h = num(b, 1)?;
    if h >= 128 {
        let n = h - 127;
        let pairs = take(b, n.div_ceil(2))?;
        return Ok((0..n)
            .map(|i| usize::from((pairs[i / 2] >> (4 - 4 * (i % 2))) & 15))
            .collect());
    }
    let mut stream = take(b, h)?;
    let t = Table::parse(&mut stream, 6, 11)?;
    let mut r = Reverse::new(stream)?;
    let mut states = [r.get(t.log)?, r.get(t.log)?];
    let mut out = Vec::new();
    loop {
        check(out.len() < 255)?;
        let c = t.cells[states[0]];
        out.push(c.symbol);
        if c.bits > r.left {
            out.push(t.cells[states[1]].symbol);
            break;
        }
        states[0] = c.base + r.get(c.bits)?;
        states.swap(0, 1);
    }
    check(out.len() <= 255)?;
    Ok(out)
}

#[derive(Clone, Default)]
pub(super) struct Tree {
    log: usize,
    slots: Vec<(u8, usize)>,
}
impl Tree {
    pub fn parse(b: &mut &[u8]) -> Result<Self> {
        let mut w = weights(b)?;
        check(w.iter().all(|&v| v <= 11))?;
        let total: usize = w.iter().map(|v| (1usize << v) / 2).sum();
        check(total > 0 && total < 2048)?;
        let log = total.ilog2() as usize + 1;
        let rest = (1usize << log) - total;
        check(rest.is_power_of_two())?;
        w.push(rest.ilog2() as usize + 1);
        let mut slots = Vec::new();
        for weight in 1..=log {
            for (sym, &v) in w.iter().enumerate() {
                if v == weight {
                    slots.resize(slots.len() + (1 << (v - 1)), (sym as u8, log + 1 - v))
                }
            }
        }
        check(slots.len() == 1 << log)?;
        Ok(Self { log, slots })
    }
    fn stream(&self, src: &[u8], n: usize, out: &mut Vec<u8>) -> Result<()> {
        let mut r = Reverse::new(src)?;
        for _ in 0..n {
            let peek = r.left.min(self.log);
            let index = bits(src, r.left - peek, peek)? << (self.log - peek);
            let &(sym, len) = self.slots.get(index).ok_or_else(invalid)?;
            r.left = r.left.checked_sub(len).ok_or_else(invalid)?;
            out.push(sym)
        }
        check(r.left == 0)
    }
    pub fn literals(&mut self, b: &mut &[u8], max: usize) -> Result<Vec<u8>> {
        let first = *b.first().ok_or_else(invalid)?;
        let kind = first & 3;
        let fmt = (first >> 2) & 3;
        if kind < 2 {
            let n = match fmt {
                1 => num(b, 2)? >> 4,
                3 => num(b, 3)? >> 4,
                _ => num(b, 1)? >> 3,
            };
            check(n <= max)?;
            return if kind == 0 {
                Ok(take(b, n)?.to_vec())
            } else {
                Ok(vec![num(b, 1)? as u8; n])
            };
        }
        let size = usize::from(fmt.max(1)) + 2;
        let width = size * 4 - 2;
        let header = num(b, size)? >> 4;
        let n = header & ((1 << width) - 1);
        check(n <= max)?;
        let mut data = take(b, header >> width)?;
        if kind == 2 {
            *self = Self::parse(&mut data)?
        }
        let mut out = Vec::with_capacity(n);
        if fmt != 0 {
            let sizes = [num(&mut data, 2)?, num(&mut data, 2)?, num(&mut data, 2)?];
            let chunk = n.div_ceil(4);
            check(3 * chunk <= n)?;
            for len in sizes {
                self.stream(take(&mut data, len)?, chunk, &mut out)?
            }
        }
        self.stream(data, n - out.len(), &mut out)?;
        Ok(out)
    }
}
