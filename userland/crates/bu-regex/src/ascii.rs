//! Whole-match scans for simple ASCII programs. A match cannot start or
//! end inside a UTF-8 scalar, even when the input also has malformed bytes.
use super::prefix::{chunk, scan, splat, zeros};
use super::{Inst, Item, Prog};
use std::ops::Range;

pub(super) enum Scan {
    Run(Run),
    Delimited(Delimited),
    Choices(Choices),
}

impl Scan {
    pub(super) fn new(p: &Prog) -> Option<Self> {
        Run::new(p)
            .map(Self::Run)
            .or_else(|| Delimited::new(p).map(Self::Delimited))
            .or_else(|| Choices::new(p).map(Self::Choices))
    }

    pub(super) fn find(&self, text: &[u8]) -> Option<Range<usize>> {
        match self {
            Self::Run(run) => run.find(text),
            Self::Delimited(field) => field.find(text),
            Self::Choices(choices) => choices.find(text),
        }
    }
}

pub(super) struct Run {
    lo: u8,
    hi: u8,
    width: usize,
}

// Accept a single program, including the final jump of a singleton union.
fn body(p: &Prog) -> Option<&[Inst]> {
    if p.icase {
        return None;
    }
    match p.insts.as_slice() {
        [Inst::Save(0), body @ .., Inst::Save(1), Inst::Match] => Some(body),
        [Inst::Save(0), body @ .., Inst::Save(1), Inst::Jmp(to), Inst::Match]
            if *to as usize == p.insts.len() - 1 =>
        {
            Some(body)
        }
        _ => None,
    }
}

impl Run {
    pub(super) fn new(p: &Prog) -> Option<Self> {
        let code = body(p)?;
        let Inst::Bracket(index) = *code.first()? else {
            return None;
        };
        let bracket = &p.brackets[index as usize];
        let &[Item::Range(lo, hi)] = bracket.items.as_slice() else {
            return None;
        };
        if bracket.negate
            || !lo.is_ascii()
            || !hi.is_ascii()
            || !(2..=8).contains(&code.len())
            || !code
                .iter()
                .all(|&op| matches!(op, Inst::Bracket(i) if i == index))
        {
            return None;
        }
        Some(Self {
            lo: lo as u8,
            hi: hi as u8,
            width: code.len(),
        })
    }

    pub(super) fn find(&self, text: &[u8]) -> Option<Range<usize>> {
        let mut i = 0;
        if text.len() < self.width {
            return None;
        }
        let high = u64::from_le_bytes([0x80; 8]);
        let lower = u64::from_le_bytes([128 - self.lo; 8]);
        let upper = u64::from_le_bytes([127 - self.hi; 8]);
        while let Some(chunk) = text[i..].first_chunk::<8>() {
            let word = u64::from_le_bytes(*chunk);
            // Each seven-bit lane plus its bias fits in a byte. The
            // high bits indicate >= lo and > hi, respectively.
            let low = word & !high;
            let hits = (low + lower) & !(low + upper) & !word & high;
            let mut next = i + 8;
            if hits != 0 {
                let pairs = hits & (hits >> 8);
                let starts = if self.width <= 4 {
                    pairs & (pairs >> (8 * (self.width - 2)))
                } else {
                    let fours = pairs & (pairs >> 16);
                    fours & (fours >> (8 * (self.width - 4)))
                };
                if starts != 0 {
                    let start = i + starts.trailing_zeros() as usize / 8;
                    return Some(start..start + self.width);
                }
                // A run can cross into the next word only at a suffix of hits.
                next -= (!hits & high).leading_zeros() as usize / 8;
            }
            if next > text.len() - self.width || i == text.len() - 8 {
                return None;
            }
            i = next.min(text.len() - 8);
        }
        let mut count = 0;
        for &byte in &text[i..] {
            i += 1;
            count = if (self.lo..=self.hi).contains(&byte) {
                count + 1
            } else {
                0
            };
            if count == self.width {
                return Some(i - count..i);
            }
        }
        None
    }
}

fn literal(code: &[Inst]) -> Option<Vec<u8>> {
    if !(1..=32).contains(&code.len()) {
        return None;
    }
    code.iter()
        .map(|inst| match inst {
            Inst::Rune(super::Unit::Scalar(c)) if c.is_ascii() => Some(*c as u8),
            _ => None,
        })
        .collect()
}

fn members(p: &Prog, index: u32) -> Option<u128> {
    let b = &p.brackets[index as usize];
    if b.negate {
        return None;
    }
    let mut mask = 0;
    for item in &b.items {
        match *item {
            Item::Scalar(c) if c.is_ascii() => mask |= 1u128 << c as u8,
            Item::Range(lo, hi) if lo.is_ascii() && hi.is_ascii() => {
                for byte in lo as u8..=hi as u8 {
                    mask |= 1u128 << byte;
                }
            }
            _ => return None,
        }
    }
    Some(mask)
}

fn contains(mask: u128, byte: u8) -> bool {
    byte.is_ascii() && mask & (1u128 << byte) != 0
}

pub(super) struct Delimited {
    head: Vec<u8>,
    class: u128,
    tail: super::prefix::Prefix,
}

impl Delimited {
    pub(super) fn new(p: &Prog) -> Option<Self> {
        let code = body(p)?;
        let n = code.iter().position(|op| matches!(op, Inst::Bracket(_)))?;
        let [Inst::Bracket(index), Inst::Split(a, b), Inst::Bracket(copy), Inst::Jmp(back), rest @ ..] =
            &code[n..]
        else {
            return None;
        };
        // One mandatory atom followed by a star over the same bracket.
        let split = n as u32 + 2;
        if index != copy || (*a, *b, *back) != (split + 1, split + 3, split) {
            return None;
        }
        let head = literal(&code[..n])?;
        let bytes = literal(rest)?;
        let class = members(p, *index)?;
        // The two delimiters make the maximal class run unique. A failed
        // candidate cannot cause another scan over the same run.
        if contains(class, *head.last()?) || contains(class, bytes[0]) {
            return None;
        }
        Some(Self {
            head,
            class,
            tail: super::prefix::Prefix::literal(bytes),
        })
    }

    pub(super) fn find(&self, text: &[u8]) -> Option<Range<usize>> {
        let mut from = self.head.len() + 1;
        loop {
            let hit = self.tail.find(text.get(from..)?, false)?;
            let end = from + hit.start;
            let mut start = end;
            while start > self.head.len() && contains(self.class, text[start - 1]) {
                start -= 1;
            }
            if start < end && text[..start].ends_with(&self.head) {
                return Some(start - self.head.len()..from + hit.end);
            }
            from = end + 1;
        }
    }
}

pub(super) struct Choices {
    arms: Vec<Vec<u8>>,
    suffix: u128,
    min: usize,
    masks: [u64; 3],
}

impl Choices {
    fn new(p: &Prog) -> Option<Self> {
        // A group of literal alternatives with a common final bracket.
        let [Inst::Clear(..), Inst::Save(_), branches @ .., Inst::Save(_), Inst::Bracket(index)] =
            body(p)?
        else {
            return None;
        };
        let mut arms = Vec::new();
        let mut pc = 3;
        let end = pc + branches.len();
        while let Inst::Split(a, b) = p.insts[pc] {
            let next = b as usize;
            if a as usize != pc + 1
                || next <= pc + 2
                || next >= end
                || arms.len() >= 7
                || !matches!(p.insts[next-1], Inst::Jmp(to) if to as usize == end)
            {
                return None;
            }
            arms.push(literal(&p.insts[pc + 1..next - 1])?);
            pc = next;
        }
        if arms.is_empty() {
            return None;
        }
        arms.push(literal(&p.insts[pc..end])?);
        arms.sort_by_key(|arm| std::cmp::Reverse(arm.len()));
        let min = arms.last()?.len();
        // Mask out bits that differ between alternatives.
        let masks = [0, min / 2, min - 1]
            .map(|i| splat(arms.iter().fold(0xff, |m, arm| m & !(arm[i] ^ arms[0][i]))));
        Some(Self {
            arms,
            suffix: members(p, *index)?,
            min,
            masks,
        })
    }

    fn find(&self, text: &[u8]) -> Option<Range<usize>> {
        let last = self.min - 1;
        let middle = self.min / 2;
        let first = splat(self.arms[0][0]);
        let center = splat(self.arms[0][middle]);
        let other = splat(self.arms[0][last]);
        scan(
            text.len().checked_sub(self.min)?,
            |i| {
                zeros(
                    ((chunk(text, i) ^ first) & self.masks[0])
                        | ((chunk(text, i + middle) ^ center) & self.masks[1])
                        | ((chunk(text, i + last) ^ other) & self.masks[2]),
                )
            },
            |pos| {
                let rest = &text[pos..];
                if (rest[0] ^ self.arms[0][0]) & self.masks[0] as u8 != 0 {
                    return None;
                }
                self.arms.iter().find_map(|arm| {
                    let &byte = rest.get(arm.len())?;
                    (contains(self.suffix, byte) && rest.starts_with(arm))
                        .then_some(pos..pos + arm.len() + 1)
                })
            },
        )
    }
}
