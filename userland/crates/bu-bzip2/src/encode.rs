use super::{promote, sort, BLOCK, END, GROUP, MAX_BITS, SYMBOLS, TABLES, UNIT};
use bu_crc::crc32_bzip2;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io::{self, BufWriter, Read, Write};

/// Per-block diagnostics, reported without retaining earlier blocks.
pub struct BlockStats {
    pub crc: u32,
    pub combined: u32,
    pub size: usize,
    pub symbols: usize,
    pub alphabet: usize,
    pub tables: usize,
    pub origin: usize,
}

// §2.1. Append fields of up to 48 bits and drain whole bytes.
struct Bits<W: Write> {
    out: BufWriter<W>,
    value: u64,
    pending: usize,
}
impl<W: Write> Bits<W> {
    fn push(&mut self, width: usize, value: u64) -> io::Result<()> {
        self.value = (self.value << width) | value;
        self.pending += width;
        while self.pending >= 8 {
            self.pending -= 8;
            self.out.write_all(&[(self.value >> self.pending) as u8])?;
        }
        Ok(())
    }
    fn alphabet(&mut self, block: &[u8]) -> io::Result<Vec<u8>> {
        // §2.2.3.2.1. Build the initial MTF dictionary in byte order.
        let mut masks = [0u16; 16];
        let mut present = 0u16;
        for &byte in block {
            let i = usize::from(byte >> 4);
            present |= 0x8000 >> i;
            masks[i] |= 0x8000 >> (byte & 15);
        }
        self.push(16, present.into())?;
        let mut stack = Vec::with_capacity(256);
        for (i, mask) in masks.into_iter().enumerate() {
            if mask == 0 {
                continue;
            }
            self.push(16, mask.into())?;
            for j in 0..16 {
                if mask & (0x8000 >> j) != 0 {
                    stack.push((16 * i + j) as u8)
                }
            }
        }
        Ok(stack)
    }
    fn block(&mut self, block: &[u8], crc: u32, combined: u32) -> io::Result<BlockStats> {
        let (last, origin) = sort::transform(block);
        self.push(48, BLOCK)?;
        self.push(32, crc.into())?;
        self.push(1, 0)?; // §2.2.3.1: never randomise.
        self.push(24, origin as u64)?;
        let stack = self.alphabet(block)?;
        let symbols = transform(&last, &stack);
        let alphabet = stack.len() + 2;
        let (lengths, selectors) = cluster(&symbols, alphabet);

        // §2.2.3.2.2. MTF positions encoded as unary, terminated by 0.
        self.push(3, lengths.len() as u64)?;
        self.push(15, selectors.len() as u64)?;
        let mut order = [0, 1, 2, 3, 4, 5];
        for &index in &selectors {
            let rank = order.iter().position(|&v| v == index).unwrap();
            promote(&mut order, rank);
            self.push(rank + 1, (1 << (rank + 1)) - 2)?;
        }
        // §2.2.3.2.3 and RFC 1951 §3.2.2. Emit the length deltas
        // and assign codes in increasing length, then symbol order.
        let mut codes = Vec::new();
        for table in &lengths {
            let mut len = table[0];
            self.push(5, len.into())?;
            for &width in &table[..alphabet] {
                while len < width {
                    self.push(2, 2)?;
                    len += 1;
                }
                while len > width {
                    self.push(2, 3)?;
                    len -= 1;
                }
                self.push(1, 0)?;
            }
            let mut code = 0;
            let mut map = [0u32; SYMBOLS];
            for width in 1..=MAX_BITS as u8 {
                code *= 2;
                for (sym, &n) in table[..alphabet].iter().enumerate() {
                    if n == width {
                        map[sym] = code;
                        code += 1;
                    }
                }
            }
            codes.push(map);
        }
        for (group, selector) in symbols.chunks(GROUP).zip(selectors) {
            let i = selector as usize;
            for &sym in group {
                let s = sym as usize;
                self.push(lengths[i][s] as usize, codes[i][s].into())?;
            }
        }
        Ok(BlockStats {
            crc,
            combined,
            size: block.len(),
            symbols: symbols.len(),
            alphabet: stack.len(),
            tables: lengths.len(),
            origin,
        })
    }
}

// §§2.2.1.3–5. The low bits of (zeros + 1), below its leading one,
// are RUNA and RUNB in transmission order.
fn transform(last: &[u8], stack: &[u8]) -> Vec<u16> {
    let mut dictionary = super::mtf::Dictionary::new(stack);
    let mut result = Vec::with_capacity(last.len() + 1);
    let mut zeros = 1;
    for &byte in last {
        if byte == dictionary.front() {
            zeros += 1;
            continue;
        }
        while zeros > 1 {
            result.push((zeros & 1) as u16);
            zeros >>= 1;
        }
        zeros = 1;
        let rank = dictionary.encode(byte);
        result.push(rank as u16 + 1);
    }
    while zeros > 1 {
        result.push((zeros & 1) as u16);
        zeros >>= 1;
    }
    result.push(stack.len() as u16 + 1);
    result
}

type Lengths = [u8; SYMBOLS];

// Huffman (1952), merging the two least weights. Use symbol order to
// break ties deterministically. Flatten frequencies until the longest
// path fits §2.2.1.5. Assign codes to absent symbols too.
fn huffman(freq: &mut [u32]) -> Lengths {
    let n = freq.len();
    let mut parents = [0; 2 * SYMBOLS];
    let mut depths = [0; 2 * SYMBOLS];
    loop {
        let mut queue = BinaryHeap::with_capacity(n);
        for (symbol, &weight) in freq.iter().enumerate() {
            queue.push(Reverse((weight.max(1), symbol)));
        }
        for node in n..(2 * n - 1) {
            let Reverse((a, i)) = queue.pop().unwrap();
            let Reverse((b, j)) = queue.pop().unwrap();
            parents[i] = node;
            parents[j] = node;
            queue.push(Reverse((a + b, node)));
        }
        for i in (0..2 * n - 2).rev() {
            depths[i] = depths[parents[i]] + 1;
        }
        if depths[..n].iter().all(|&v| v <= MAX_BITS as u8) {
            let mut result = [0; SYMBOLS];
            result[..n].copy_from_slice(&depths[..n]);
            return result;
        }
        for weight in freq.iter_mut() {
            *weight = 1 + *weight / 2;
        }
    }
}

// Encoder policy (not wire constants): seed the tables with contiguous
// ranges of similar total mass. Reassign each group by encoded bit cost,
// then rebuild its winning tree. Stable ties favour smaller selectors.
fn cluster(symbols: &[u16], alphabet: usize) -> (Vec<Lengths>, Vec<u8>) {
    let count = (symbols.len() / 800 + 2).min(TABLES);
    let mut histogram = [0usize; SYMBOLS];
    for &s in symbols {
        histogram[s as usize] += 1;
    }
    let mut lengths = vec![[12; SYMBOLS]; count];
    let mut total = 0;
    for (s, &freq) in histogram.iter().enumerate().take(alphabet) {
        let bucket = (total + freq / 2) * count / symbols.len();
        lengths[bucket.min(count - 1)][s] = 0;
        total += freq;
    }
    let mut selectors = vec![0; symbols.len().div_ceil(GROUP)];
    for _ in 0..6 {
        let mut freq = [[0u32; SYMBOLS]; TABLES];
        let mut changed = false;
        // One 10-bit field per table. Even a full group of the longest
        // codes sums to 50 * 20 = 1000, so fields cannot carry into one
        // another. The initial estimates (0 or 12) fit the same bound.
        const WIDTH: usize = 10;
        const MASK: u64 = (1 << WIDTH) - 1;
        const {
            assert!(GROUP * MAX_BITS <= MASK as usize && TABLES * WIDTH <= 64);
        }
        let mut costs = [0u64; SYMBOLS];
        for (i, table) in lengths.iter().enumerate() {
            for (cost, &len) in costs.iter_mut().zip(table) {
                *cost |= u64::from(len) << (i * WIDTH);
            }
        }
        for (chunk, sel) in symbols.chunks(GROUP).zip(&mut selectors) {
            let sum: u64 = chunk.iter().map(|&s| costs[s as usize]).sum();
            let mut best = sum & MASK;
            let mut choice = 0;
            for i in 1..count {
                let cost = (sum >> (i * WIDTH)) & MASK;
                if cost < best {
                    best = cost;
                    choice = i;
                }
            }
            changed |= *sel != choice as u8;
            *sel = choice as u8;
            for &s in chunk {
                freq[choice][s as usize] += 1;
            }
        }
        for (i, table) in lengths.iter_mut().enumerate() {
            *table = huffman(&mut freq[i][..alphabet]);
        }
        if !changed {
            break;
        }
    }
    (lengths, selectors)
}

struct Block<'a> {
    report: &'a mut dyn FnMut(BlockStats),
    data: Vec<u8>,
    limit: usize,
    crc: u32,
    combined: u32,
}
impl Block<'_> {
    fn emit(&mut self, bits: &mut Bits<impl Write>) -> io::Result<()> {
        if !self.data.is_empty() {
            self.combined = self.combined.rotate_left(1) ^ self.crc;
            (self.report)(bits.block(&self.data, self.crc, self.combined)?);
            self.crc = 0;
            self.data.clear();
        }
        Ok(())
    }

    // §2.2.1.1. Place whole runs to keep the count byte in the same
    // block as the preceding four repetitions.
    fn run(&mut self, bits: &mut Bits<impl Write>, byte: u8, n: usize) -> io::Result<()> {
        let encoded = if n >= 4 { 5 } else { n };
        if self.data.len() + encoded > self.limit {
            self.emit(bits)?;
        }
        self.crc = if n == 1 {
            crc32_bzip2(self.crc, &[byte])
        } else {
            crc32_bzip2(self.crc, &[byte; 255][..n])
        };
        self.data.resize(self.data.len() + n.min(4), byte);
        if n >= 4 {
            self.data.push((n - 4) as u8);
        }
        Ok(())
    }
}

/// Write a single deterministic member at block level 1 through 9.
pub fn encode(input: impl Read, out: impl Write, level: u8) -> io::Result<()> {
    encode_observed(input, out, level, |_| {})
}

/// Encode one member, reporting each completed block in stream order.
pub fn encode_observed(
    mut input: impl Read,
    out: impl Write,
    level: u8,
    mut report: impl FnMut(BlockStats),
) -> io::Result<()> {
    if !(1..=9).contains(&level) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid bzip2 level",
        ));
    }
    let limit = UNIT * usize::from(level);
    let mut bits = Bits {
        out: BufWriter::new(out),
        value: 0,
        pending: 0,
    };
    bits.out.write_all(&[b'B', b'Z', b'h', b'0' + level])?;
    let mut block = Block {
        report: &mut report,
        data: Vec::with_capacity(limit),
        limit,
        crc: 0,
        combined: 0,
    };
    let mut buffer = [0u8; 32768];
    let (mut byte, mut n) = (0, 0);
    loop {
        let size = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(size) => size,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        for &b in &buffer[..size] {
            if n != 0 && (byte != b || n == 255) {
                block.run(&mut bits, byte, n)?;
                n = 0;
            }
            byte = b;
            n += 1;
        }
    }
    if n != 0 {
        block.run(&mut bits, byte, n)?;
    }
    block.emit(&mut bits)?;
    bits.push(48, END)?;
    bits.push(32, block.combined.into())?;
    bits.push((8 - bits.pending) % 8, 0)?;
    bits.out.flush()
}
