//! Write one compressed block, RFC 8878 sections 3.1.1.3, 4.1, and 4.2.
use super::*;
use crate::matcher::Sequences;

/// Bits in the order the reverse reader expects: the last written are the
/// first read.
#[derive(Default)]
struct Bits {
    data: Vec<u8>,
    hold: u64,
    held: usize,
}
impl Bits {
    fn put(&mut self, v: usize, n: usize) {
        // At most 7 bits are held, and no field is longer than 32.
        self.hold |= (v as u64) << self.held;
        self.held += n;
        while self.held >= 8 {
            self.data.push(self.hold as u8);
            self.hold >>= 8;
            self.held -= 8;
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.held != 0 {
            self.data.push(self.hold as u8);
        }
        self.data
    }
    /// End a stream that is read backwards with its marker bit.
    fn close(mut self) -> Vec<u8> {
        self.put(1, 1);
        self.finish()
    }
}

/// A decoding table's cells, ordered for encoding.
struct Encoder {
    log: usize,
    cells: Vec<Cell>,
    /// For each symbol, its cells in the order that divides the states.
    slots: Vec<Vec<u16>>,
}
impl Encoder {
    fn new(table: Table) -> Self {
        let symbols = table.cells.iter().map(|c| c.symbol).max().unwrap_or(0) + 1;
        let mut slots = vec![Vec::new(); symbols];
        for (i, c) in table.cells.iter().enumerate() {
            slots[c.symbol].push(i as u16);
        }
        Self {
            log: table.log,
            cells: table.cells,
            slots,
        }
    }
    /// The state to end on for a symbol with no successor.
    fn last(&self, symbol: usize) -> usize {
        self.slots[symbol][0] as usize
    }
    /// The state that yields `symbol` and leads to `next`. Writes the bits
    /// that select `next`.
    fn step(&self, symbol: usize, next: usize, bits: &mut Bits) -> usize {
        let slots = &self.slots[symbol];
        // A symbol's cells have ranks from its count to twice its count, and
        // a cell's rank is the leading part of the states it leads to.
        let full = next + self.cells.len();
        let mut n = self.log - slots.len().ilog2() as usize;
        if full >> n < slots.len() {
            n -= 1;
        }
        let state = slots[(full >> n) - slots.len()] as usize;
        bits.put(next - self.cells[state].base, n);
        state
    }
}

/// Scale counts to a power of two, keeping every symbol that occurs.
fn normalize(counts: &[usize], log: usize) -> Vec<i32> {
    let total: usize = counts.iter().sum();
    let size = 1usize << log;
    let mut out: Vec<i32> = counts
        .iter()
        .map(|&c| {
            if c == 0 {
                0
            } else {
                ((c * size + total / 2) / total).max(1) as i32
            }
        })
        .collect();
    loop {
        let excess = out.iter().map(|&n| n as i64).sum::<i64>() - size as i64;
        if excess == 0 {
            return out;
        }
        // Take from, or give to, the most common symbol: it changes least.
        let top = (0..out.len()).max_by_key(|&i| out[i]).unwrap_or(0);
        if excess < 0 {
            out[top] -= excess as i32;
        } else {
            let room = i64::from((out[top] / 4).max(1));
            out[top] -= excess.min(room) as i32;
        }
    }
}

/// Section 4.1.1, the reverse of `Table::parse`.
fn describe(counts: &[i32], log: usize) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.put(log - 5, 4);
    let mut remaining = 1usize << log;
    let mut i = 0;
    while remaining != 0 {
        let n = (remaining + 1).ilog2() as usize;
        let cut = (2 << n) - (remaining + 2);
        let v = (counts[i] + 1) as usize;
        if v < cut {
            bits.put(v, n);
        } else if v < 1 << n {
            bits.put(v, n);
            bits.put(0, 1);
        } else {
            bits.put(v + cut - (1 << n), n);
            bits.put(1, 1);
        }
        remaining -= counts[i].unsigned_abs() as usize;
        i += 1;
        if v == 1 {
            let mut run = counts[i..].iter().take_while(|&&c| c == 0).count();
            i += run;
            while run >= 3 {
                bits.put(3, 2);
                run -= 3;
            }
            bits.put(run, 2);
        }
    }
    bits.finish()
}

fn histogram(codes: impl Iterator<Item = usize>, size: usize) -> Vec<usize> {
    let mut counts = vec![0; size];
    codes.for_each(|c| counts[c] += 1);
    let used = counts.iter().rposition(|&n| n != 0).map_or(0, |i| i + 1);
    counts.truncate(used);
    counts
}

/// The size in bits of symbols with these counts under a distribution.
fn cost(counts: &[usize], table: &[i32], log: usize) -> Option<f64> {
    let mut bits = 0.0;
    for (i, &n) in counts.iter().enumerate().filter(|(_, &n)| n != 0) {
        let share = table.get(i).filter(|&&s| s != 0)?.unsigned_abs();
        bits += n as f64 * (log as f64 - f64::from(share).log2());
    }
    Some(bits)
}

/// Choose the cheapest of the three table modes for one kind of code.
fn choose(kind: usize, codes: impl Iterator<Item = usize>) -> (usize, Vec<u8>, Encoder) {
    let counts = histogram(codes, 64);
    let total: usize = counts.iter().sum();
    let distinct = counts.iter().filter(|&&n| n != 0).count();
    let (standard, standard_log) = Table::standard(kind);
    if distinct == 1 && (total > 2 || counts.len() > standard.len()) {
        let symbol = counts.len() - 1;
        let table = Table {
            log: 0,
            cells: vec![Cell {
                symbol,
                ..Cell::default()
            }],
        };
        return (1, vec![symbol as u8], Encoder::new(table));
    }
    let most = if kind == 1 { 8 } else { 9 };
    let least = (distinct.next_power_of_two().ilog2() as usize).max(5);
    let log = (total.ilog2() as usize).clamp(least, most.max(least));
    let fitted = normalize(&counts, log);
    let header = describe(&fitted, log);
    let price = cost(&counts, &fitted, log).unwrap_or(f64::MAX) + 8.0 * header.len() as f64;
    if (distinct > 1 || counts.len() > standard.len())
        && cost(&counts, standard, standard_log).is_none_or(|c| price < c)
    {
        return (2, header, Encoder::new(Table::build(&fitted, log)));
    }
    (
        0,
        Vec::new(),
        Encoder::new(Table::build(standard, standard_log)),
    )
}

fn sequences(list: &[[usize; 3]], out: &mut Vec<u8>) {
    let n = list.len();
    match n {
        0..=127 => out.push(n as u8),
        128..=0x7eff => out.extend([128 + (n >> 8) as u8, n as u8]),
        _ => {
            out.push(255);
            out.extend_from_slice(&(n - 0x7f00).to_le_bytes()[..2]);
        }
    }
    if n == 0 {
        return;
    }
    let codes: Vec<[usize; 3]> = list
        .iter()
        .map(|&[run, offset, len]| {
            [
                LL.partition_point(|&x| x <= run) - 1,
                offset.ilog2() as usize,
                ML.partition_point(|&x| x <= len) - 1,
            ]
        })
        .collect();
    let tables: [_; 3] = std::array::from_fn(|i| choose(i, codes.iter().map(|c| c[i])));
    out.push((tables[0].0 << 6 | tables[1].0 << 4 | tables[2].0 << 2) as u8);
    for (_, header, _) in &tables {
        out.extend_from_slice(header);
    }
    // The stream is read from its end, so write the last sequence first.
    let mut bits = Bits::default();
    let mut state = [0; 3];
    for (k, (&[run, offset, len], code)) in list.iter().zip(&codes).enumerate().rev() {
        for i in [1, 2, 0] {
            state[i] = if k + 1 == n {
                tables[i].2.last(code[i])
            } else {
                tables[i].2.step(code[i], state[i], &mut bits)
            };
        }
        bits.put(run - LL[code[0]], width(LL, code[0]));
        bits.put(len - ML[code[2]], width(ML, code[2]));
        bits.put(offset - (1 << code[1]), code[1]);
    }
    for i in [2, 1, 0] {
        bits.put(state[i], tables[i].2.log);
    }
    out.extend(bits.close());
}

/// Code lengths of at most 11 bits (section 4.2.1), or none for fewer than
/// two symbols.
fn lengths(counts: &[usize]) -> Option<Vec<usize>> {
    let mut weights = counts.to_vec();
    loop {
        // Join the two lightest trees until one is left.
        let mut parent = vec![0; counts.len()];
        let mut heap: std::collections::BinaryHeap<_> = weights
            .iter()
            .enumerate()
            .filter(|(_, &n)| n != 0)
            .map(|(i, &n)| std::cmp::Reverse((n, i)))
            .collect();
        if heap.len() < 2 {
            return None;
        }
        while let (Some(a), Some(b)) = (heap.pop(), heap.pop()) {
            let id = parent.len();
            parent.push(0);
            parent[a.0 .1] = id;
            parent[b.0 .1] = id;
            if heap.is_empty() {
                break;
            }
            heap.push(std::cmp::Reverse((a.0 .0 + b.0 .0, id)));
        }
        let root = parent.len() - 1;
        let mut depth = vec![0; parent.len()];
        for i in (0..root).rev() {
            if parent[i] != 0 {
                depth[i] = depth[parent[i]] + 1;
            }
        }
        depth.truncate(counts.len());
        if depth.iter().all(|&d| d <= 11) {
            return Some(depth);
        }
        // Flatten the counts, which shortens the longest codes.
        for n in weights.iter_mut().filter(|n| **n != 0) {
            *n = *n / 2 + 1;
        }
    }
}

/// Section 4.2.1.2: weights with two alternating FSE states.
fn squeeze(weights: &[usize]) -> Option<Vec<u8>> {
    let counts = histogram(weights.iter().copied(), 12);
    let n = weights.len();
    if n < 3 || counts.iter().filter(|&&c| c != 0).count() < 2 {
        return None;
    }
    let log = (n.ilog2() as usize).clamp(5, 6);
    let fitted = normalize(&counts, log);
    let mut out = describe(&fitted, log);
    let table = Encoder::new(Table::build(&fitted, log));
    let mut bits = Bits::default();
    let mut state = [0; 2];
    for (i, &w) in weights.iter().enumerate().rev() {
        let s = &mut state[i % 2];
        *s = if i + 2 >= n {
            table.last(w)
        } else {
            table.step(w, *s, &mut bits)
        };
    }
    bits.put(state[1], log);
    bits.put(state[0], log);
    out.extend(bits.close());
    (out.len() < 128).then_some(out)
}

/// Literals with a Huffman tree, when that is smaller than storing them.
fn huffman(literals: &[u8]) -> Option<Vec<u8>> {
    if literals.len() < 64 {
        return None;
    }
    let counts = histogram(literals.iter().map(|&b| b as usize), 256);
    let lengths = lengths(&counts)?;
    let log = lengths.iter().copied().max()?;
    let weights: Vec<usize> = lengths
        .iter()
        .map(|&n| if n == 0 { 0 } else { log + 1 - n })
        .collect();
    // The last weight is implied.
    let shown = &weights[..weights.len() - 1];
    let mut body = Vec::new();
    let packed = squeeze(shown);
    let direct = shown.len().div_ceil(2);
    match packed {
        Some(data) if shown.len() > 128 || data.len() < direct => {
            body.push(data.len() as u8);
            body.extend(data);
        }
        _ if shown.len() <= 128 => {
            body.push(127 + shown.len() as u8);
            body.extend(
                shown
                    .chunks(2)
                    .map(|w| (w[0] << 4 | w.get(1).copied().unwrap_or(0)) as u8),
            );
        }
        _ => return None,
    }
    // Section 4.2.1.3: codes rise with the weight, then with the symbol.
    let mut codes = vec![(0, 0); counts.len()];
    let mut slot = 0;
    for weight in 1..=log {
        for (sym, _) in weights.iter().enumerate().filter(|(_, &w)| w == weight) {
            codes[sym] = (slot >> (weight - 1), log + 1 - weight);
            slot += 1 << (weight - 1);
        }
    }
    let stream = |part: &[u8]| {
        let mut bits = Bits::default();
        for &b in part.iter().rev() {
            let (code, len) = codes[b as usize];
            bits.put(code, len);
        }
        bits.close()
    };
    let n = literals.len();
    let four = n >= 256;
    if four {
        let parts: Vec<_> = literals.chunks(n.div_ceil(4)).map(stream).collect();
        for part in &parts[..3] {
            body.extend(u16::try_from(part.len()).ok()?.to_le_bytes());
        }
        parts.iter().for_each(|part| body.extend(part));
    } else {
        body.extend(stream(literals));
    }
    let largest = n.max(body.len());
    let (format, size) = match largest {
        ..=0x3ff => (usize::from(four), 3),
        0x400..=0x3fff => (2, 4),
        _ => (3, 5),
    };
    let width = size * 4 - 2;
    let head = 2 | format << 2 | n << 4 | body.len() << (4 + width);
    let mut out = head.to_le_bytes()[..size].to_vec();
    out.extend(body);
    (out.len() < n).then_some(out)
}

/// One compressed block, or none when storing the bytes is as good.
pub(super) fn compress(found: &Sequences, size: usize) -> Option<Vec<u8>> {
    let literals = &found.literals;
    let n = literals.len();
    let short = |kind: usize| match n {
        ..=31 => vec![(kind | n << 3) as u8],
        32..=4095 => (kind | 4 | n << 4).to_le_bytes()[..2].to_vec(),
        _ => (kind | 12 | n << 4).to_le_bytes()[..3].to_vec(),
    };
    let mut out = if n > 1 && literals.iter().all(|b| *b == literals[0]) {
        let mut head = short(1);
        head.push(literals[0]);
        head
    } else if let Some(data) = huffman(literals) {
        data
    } else {
        let mut head = short(0);
        head.extend(literals);
        head
    };
    sequences(&found.list, &mut out);
    (out.len() < size).then_some(out)
}
