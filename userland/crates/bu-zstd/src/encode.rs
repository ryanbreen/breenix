//! Greedy block-local matches, raw literals, and predefined FSE tables.
use super::*;

#[derive(Default)]
struct Bits {
    data: Vec<u8>,
    used: usize,
}
impl Bits {
    fn put(&mut self, v: usize, n: usize) {
        for i in 0..n {
            if self.used % 8 == 0 {
                self.data.push(0)
            }
            self.data[self.used / 8] |= (((v >> i) & 1) as u8) << (self.used % 8);
            self.used += 1;
        }
    }
}

fn compressed(src: &[u8], level: i32, tables: &[Table; 3]) -> Option<Vec<u8>> {
    let log = (14 + level / 2).clamp(10, 17) as usize;
    let mut last = vec![usize::MAX; 1 << log];
    let mut seq = Vec::new();
    let mut lit = Vec::new();
    let (mut pos, mut start) = (0, 0);
    while pos + 4 <= src.len() {
        let word = u32::from_le_bytes(src[pos..pos + 4].try_into().unwrap());
        let h = (word.wrapping_mul(2654435761) >> (32 - log)) as usize;
        let prev = std::mem::replace(&mut last[h], pos);
        if prev == usize::MAX || src[prev..prev + 4] != src[pos..pos + 4] {
            pos += 1;
            continue;
        }
        let mut len = 4;
        while pos + len < src.len() && src[prev + len] == src[pos + len] {
            len += 1
        }
        lit.extend_from_slice(&src[start..pos]);
        seq.push([pos - start, pos - prev + 3, len]);
        pos += len;
        start = pos;
    }
    if seq.is_empty() {
        return None;
    }
    lit.extend_from_slice(&src[start..]);
    let n = lit.len();
    let mut data = if n < 32 {
        vec![(n << 3) as u8]
    } else if n < 4096 {
        ((n << 4) | 4).to_le_bytes()[..2].to_vec()
    } else {
        ((n << 4) | 12).to_le_bytes()[..3].to_vec()
    };
    data.extend(lit);
    let n = seq.len();
    if n < 128 {
        data.push(n as u8)
    } else if n < 0x7f00 {
        data.extend([128 + (n >> 8) as u8, n as u8])
    } else {
        data.push(255);
        data.extend_from_slice(&(n - 0x7f00).to_le_bytes()[..2])
    }
    data.push(0);
    // Walk transitions backwards. The final symbol needs no successor.
    let mut bits = Bits::default();
    let mut state = [0; 3];
    for (k, [ll, off, ml]) in seq.into_iter().rev().enumerate() {
        let codes = [
            LL.partition_point(|&x| x <= ll) - 1,
            off.ilog2() as usize,
            ML.partition_point(|&x| x <= ml) - 1,
        ];
        for i in [1, 2, 0] {
            let (p, c) = tables[i].cells.iter().enumerate().find(|(_, c)| {
                c.symbol == codes[i]
                    && (k == 0 || (c.base..c.base + (1 << c.bits)).contains(&state[i]))
            })?;
            if k != 0 {
                bits.put(state[i] - c.base, c.bits)
            }
            state[i] = p;
        }
        bits.put(ll - LL[codes[0]], width(LL, codes[0]));
        bits.put(ml - ML[codes[2]], width(ML, codes[2]));
        bits.put(off, codes[1]);
    }
    for i in [2, 1, 0] {
        bits.put(state[i], tables[i].log)
    }
    bits.put(1, 1);
    data.extend(bits.data);
    (data.len() < src.len()).then_some(data)
}

pub fn encode(mut input: impl Read, mut out: impl Write, level: i32, checksum: bool) -> Result<()> {
    out.write_all(&MAGIC.to_le_bytes())?;
    let window = match level {
        ..=1 => 9,
        2 => 10,
        _ => 11,
    };
    out.write_all(&[u8::from(checksum) * 4, window << 3])?;
    let mut hash = Hash::new();
    let tables = std::array::from_fn(Table::predefined);
    let mut block = Vec::with_capacity(BLOCK);
    loop {
        input.by_ref().take(BLOCK as u64).read_to_end(&mut block)?;
        let end = block.len() < BLOCK;
        if checksum {
            hash.add(&block)
        }
        let (kind, len, payload) = if block.len() > 1 && block.iter().all(|&b| b == block[0]) {
            (1, block.len(), &block[..1])
        } else if let Some(c) = compressed(&block, level, &tables) {
            block = c;
            (2, block.len(), &block[..])
        } else {
            (0, block.len(), &block[..])
        };
        let header = (len << 3) | (kind << 1) | usize::from(end);
        out.write_all(&header.to_le_bytes()[..3])?;
        out.write_all(payload)?;
        if end {
            break;
        }
        block.clear();
    }
    if checksum {
        out.write_all(&hash.finish().to_le_bytes())?
    }
    out.flush()
}
