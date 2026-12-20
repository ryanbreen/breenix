//! One compressed block. Rules S1 to S7 of docs/lzop-format.md.
use crate::{Error, Work};

const NEAR: usize = 2048;
const MIDDLE: usize = 16384;
/// The longest distance any instruction can name (S5).
pub const WINDOW: usize = 49151;

struct Input<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Input<'a> {
    fn byte(&mut self) -> Result<usize, Error> {
        let b = *self.bytes.get(self.at).ok_or(Error::Data)?;
        self.at += 1;
        Ok(usize::from(b))
    }

    /// S2. A byte of 0 adds 255, and the first other byte ends the count.
    fn extended(&mut self, base: usize, work: &mut Work) -> Result<usize, Error> {
        let mut n = base;
        loop {
            work.charge()?;
            match self.byte()? {
                0 => n += 255,
                b => return Ok(n + b),
            }
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let part = self.bytes[self.at..].get(..n).ok_or(Error::Data)?;
        self.at += n;
        Ok(part)
    }
}

struct Output<'a> {
    bytes: &'a mut [u8],
    at: usize,
}

impl Output<'_> {
    fn literals(&mut self, part: &[u8]) -> Result<(), Error> {
        let room = &mut self.bytes[self.at..];
        room.get_mut(..part.len())
            .ok_or(Error::Data)?
            .copy_from_slice(part);
        self.at += part.len();
        Ok(())
    }

    /// The source may overlap the bytes being written (S3).
    fn copy(&mut self, distance: usize, n: usize) -> Result<(), Error> {
        if distance > self.at || n > self.bytes.len() - self.at {
            return Err(Error::Data);
        }
        let from = self.at - distance;
        let end = self.at + n;
        // Each pass doubles the repeated prefix.
        while self.at < end {
            let part = (self.at - from).min(end - self.at);
            self.bytes.copy_within(from..from + part, self.at);
            self.at += part;
        }
        Ok(())
    }
}

/// Fill `plain` exactly, or fail. A failure can leave part of it written.
pub fn decompress(packed: &[u8], plain: &mut [u8], work: &mut Work) -> Result<(), Error> {
    let mut input = Input {
        bytes: packed,
        at: 0,
    };
    let mut out = Output {
        bytes: plain,
        at: 0,
    };
    // Literals since the last copy. Four stands for a whole run (S6).
    let mut state = 0;
    if let Some(first @ 18..) = packed.first().copied() {
        input.at = 1;
        let n = usize::from(first) - 17;
        out.literals(input.take(n)?)?;
        state = n.min(4);
    }
    loop {
        work.charge()?;
        let op = input.byte()?;
        let trailing = if op >= 0x40 {
            let high = input.byte()?;
            out.copy(1 + (op >> 2 & 7) + (high << 3), (op >> 5) + 1)?;
            op & 3
        } else if op >= 0x10 {
            let (middle, bits) = (op >= 0x20, if op >= 0x20 { 31 } else { 7 });
            let n = match op & bits {
                0 => input.extended(bits + 2, work)?,
                n => n + 2,
            };
            let word = input.byte()? | input.byte()? << 8;
            let distance = if middle {
                1 + (word >> 2)
            } else {
                MIDDLE + ((op & 8) << 11) + (word >> 2)
            };
            if !middle && distance == MIDDLE {
                // S7. The length and the two low bits have no meaning here.
                let complete = input.at == packed.len() && out.at == out.bytes.len();
                return complete.then_some(()).ok_or(Error::Data);
            }
            out.copy(distance, n)?;
            word & 3
        } else if state == 0 {
            let n = match op {
                0 => input.extended(18, work)?,
                n => n + 3,
            };
            out.literals(input.take(n)?)?;
            state = 4;
            continue;
        } else {
            let far = (op >> 2) + (input.byte()? << 2);
            if state == 4 {
                out.copy(NEAR + 1 + far, 3)?;
            } else {
                out.copy(1 + far, 2)?;
            }
            op & 3
        };
        out.literals(input.take(trailing)?)?;
        state = trailing;
    }
}

struct Writer<'a> {
    plain: &'a [u8],
    out: Vec<u8>,
    /// The first literal not yet written.
    from: usize,
    /// The byte whose two low bits count up to three literals after a copy.
    tag: Option<usize>,
}

impl Writer<'_> {
    fn extended(&mut self, mut n: usize) {
        while n > 255 {
            self.out.push(0);
            n -= 255;
        }
        self.out.push(n as u8);
    }

    /// Write the literals before `to`. The result is the state of S6.
    fn literals(&mut self, to: usize) -> usize {
        let n = to - self.from;
        match (self.tag, n) {
            (_, 0) => return 0,
            (None, 1..=238) => self.out.push(17 + n as u8),
            (Some(tag), 1..=3) => self.out[tag] |= n as u8,
            (_, 4..=18) => self.out.push(n as u8 - 3),
            _ => {
                self.out.push(0);
                self.extended(n - 18);
            }
        }
        self.out.extend_from_slice(&self.plain[self.from..to]);
        self.from = to;
        n.min(4)
    }

    fn copy(&mut self, at: usize, distance: usize, n: usize) {
        let state = self.literals(at);
        self.from = at + n;
        if n <= 8 && distance <= NEAR {
            let d = distance - 1;
            self.tag = Some(self.out.len());
            self.out
                .extend([((n - 1) << 5 | (d & 7) << 2) as u8, (d >> 3) as u8]);
            return;
        }
        if n == 3 && state == 4 && distance > NEAR && distance <= NEAR + 1024 {
            let d = distance - NEAR - 1;
            self.tag = Some(self.out.len());
            self.out.extend([((d & 3) << 2) as u8, (d >> 2) as u8]);
            return;
        }
        let (op, longest, d) = if distance <= MIDDLE {
            (0x20, 33, distance - 1)
        } else {
            let d = distance - MIDDLE;
            (0x10 | (d >> 14) << 3, 9, d & 0x3fff)
        };
        if n <= longest {
            self.out.push((op | (n - 2)) as u8);
        } else {
            self.out.push(op as u8);
            self.extended(n - longest);
        }
        self.tag = Some(self.out.len());
        self.out.extend([(d << 2) as u8, (d >> 6) as u8]);
    }
}

/// Bytes an instruction saves against writing the same bytes as literals.
/// `run` says that at least four literals come right before it.
fn gain(distance: usize, n: usize, run: bool) -> usize {
    let short = distance <= NEAR && n <= 8;
    let cost = if short || run && n == 3 && distance <= NEAR + 1024 {
        2
    } else {
        let longest = if distance <= MIDDLE { 33 } else { 9 };
        // One more for the run header that the copy can force on its successor.
        4 + n.saturating_sub(longest).div_ceil(255)
    };
    n.saturating_sub(cost)
}

fn common(plain: &[u8], a: usize, b: usize) -> usize {
    let (left, right) = (&plain[a..], &plain[b..]);
    let words = left.chunks_exact(8).zip(right.chunks_exact(8));
    let mut n = 8 * words.take_while(|(x, y)| x == y).count();
    while right.get(n).is_some_and(|b| left[n] == *b) {
        n += 1;
    }
    n
}

const BITS: u32 = 15;
const NONE: u32 = u32::MAX;

fn hash(plain: &[u8], at: usize) -> usize {
    let word = u32::from_le_bytes([plain[at], plain[at + 1], plain[at + 2], 0]);
    (word.wrapping_mul(0x9e37_79b1) >> (32 - BITS)) as usize
}

/// Positions with the same hash, newest first, as a linked list per hash.
struct Chains {
    head: Vec<u32>,
    previous: Vec<u32>,
    next: usize,
    depth: usize,
}

impl Chains {
    /// A copy this long ends the search. It bounds the work on long repeats.
    const ENOUGH: usize = 1024;

    fn new(len: usize, level: u8) -> Self {
        Self {
            head: vec![NONE; 1 << BITS],
            previous: vec![NONE; len],
            next: 0,
            depth: match level {
                0..=1 => 1,
                2..=6 => 4,
                7 => 32,
                8 => 128,
                _ => 512,
            },
        }
    }

    fn insert(&mut self, plain: &[u8], to: usize) {
        while self.next < to.min(plain.len().saturating_sub(2)) {
            let slot = &mut self.head[hash(plain, self.next)];
            self.previous[self.next] = *slot;
            *slot = self.next as u32;
            self.next += 1;
        }
    }

    /// The copy at `at` that saves the most, as (distance, length).
    fn best(&mut self, plain: &[u8], at: usize, run: bool) -> Option<(usize, usize)> {
        if at + 3 > plain.len() {
            return None;
        }
        self.insert(plain, at);
        let mut found = None;
        let mut saved = 0;
        let mut next = self.head[hash(plain, at)];
        for _ in 0..self.depth {
            let from = next as usize;
            if next == NONE || at - from > WINDOW {
                break;
            }
            let n = common(plain, from, at);
            if n >= 3 && gain(at - from, n, run) > saved {
                saved = gain(at - from, n, run);
                found = Some((at - from, n));
            }
            if n >= Self::ENOUGH {
                break;
            }
            next = self.previous[from];
        }
        found
    }
}

/// Compress one block, if that makes it shorter.
pub fn compress(plain: &[u8], level: u8) -> Option<Vec<u8>> {
    let mut writer = Writer {
        plain,
        out: Vec::with_capacity(plain.len() / 2),
        from: 0,
        tag: None,
    };
    let mut chains = Chains::new(plain.len(), level);
    let mut at = 1;
    while at < plain.len() && writer.out.len() < plain.len() {
        let run = |at| at >= writer.from + 4;
        let Some((mut distance, mut n)) = chains.best(plain, at, run(at)) else {
            // Skip faster through input that has not matched for a while.
            at += if level < 7 {
                1 + ((at - writer.from) / 64).min(63)
            } else {
                1
            };
            continue;
        };
        // Give up one position when the next one saves more.
        while level >= 7 && n < Chains::ENOUGH {
            let next = chains.best(plain, at + 1, run(at + 1));
            match next {
                Some((d, m)) if gain(d, m, run(at + 1)) > gain(distance, n, run(at)) + 1 => {
                    (distance, n) = (d, m);
                    at += 1;
                }
                _ => break,
            }
        }
        writer.copy(at, distance, n);
        at += n;
    }
    writer.literals(plain.len());
    writer.out.extend([0x11, 0, 0]);
    (writer.out.len() < plain.len()).then_some(writer.out)
}
