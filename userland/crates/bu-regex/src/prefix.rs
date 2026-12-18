//! A required ASCII prefix can only start on a unit boundary. Keep the
//! comparison bounded even for long literals with many near matches.
use super::{Inst, Prog, Unit};
use bu_bytes::ByteSlice;
use std::ops::Range;

#[test]
fn exact_search_checks_short_tails_and_overlapping_candidates() {
    for len in 1..=32 {
        let mut key = vec![b'a'; len];
        key[len - 1] = b'b';
        let literal = Prefix::literal(key.clone());
        for pad in 0..32 {
            let mut text = vec![b'a'; pad];
            text.extend_from_slice(&key);
            assert_eq!(literal.find(&text, false), Some(pad..text.len()));
            text.pop();
            assert_eq!(literal.find(&text, false), None);
            text.push(0xff);
            assert_eq!(literal.find(&text, false), None);
        }
    }
}

pub(super) struct Prefix {
    bytes: Vec<u8>,
    first: u64,
    second: u64,
    end: u64,
    pub(super) complete: bool,
}

impl Prefix {
    pub(super) fn literal(bytes: Vec<u8>) -> Self {
        let first = splat(bytes[0]);
        let second = splat(bytes[1.min(bytes.len() - 1)]);
        let end = splat(bytes[bytes.len() - 1]);
        Self {
            bytes,
            first,
            second,
            end,
            complete: true,
        }
    }

    pub(super) fn new(p: &Prog) -> Option<Self> {
        let mut bytes = Vec::new();
        let mut complete = true;
        for (pc, inst) in p.insts.iter().enumerate() {
            match *inst {
                Inst::Save(_) | Inst::Clear(..) => {}
                Inst::Jmp(to) if to as usize == pc + 1 => {}
                Inst::Assert(_) => complete = false,
                Inst::Rune(Unit::Scalar(c)) if c.is_ascii() && bytes.len() < 32 => {
                    bytes.push(c as u8);
                }
                Inst::Match => break,
                _ => {
                    complete = false;
                    break;
                }
            }
        }
        (!bytes.is_empty()).then(|| Self {
            complete,
            ..Self::literal(bytes)
        })
    }

    #[inline]
    pub(super) fn find(&self, text: &[u8], fold: bool) -> Option<Range<usize>> {
        if fold {
            self.folded(text)
        } else {
            self.exact(text)
        }
    }

    fn folded(&self, text: &[u8]) -> Option<Range<usize>> {
        let key = &self.bytes;
        let last = key.len() - 1;
        let count = text.len().checked_sub(last)?;
        let verify = |pos: usize| {
            let first = text[pos];
            if first.is_ascii() && !first.eq_ignore_ascii_case(&key[0]) {
                return None;
            }
            let part = &text[pos..pos + key.len()];
            if part.is_ascii() {
                return part
                    .eq_ignore_ascii_case(key)
                    .then_some(pos..pos + key.len());
            }
            // Compare units only at a candidate. Checking the entire tail
            // for ASCII on successive matches would be quadratic.
            let mut units = text[pos..].units();
            let mut end = pos;
            for &byte in key {
                let c = units.next()?.scalar()?;
                if super::fold(c) != char::from(byte.to_ascii_lowercase()) {
                    return None;
                }
                end += c.len_utf8();
            }
            Some(pos..end)
        };
        // A folded scalar can change width. In that case filter on
        // the first byte only and admit non-ASCII candidates.
        let first = self.first;
        let end = self.end;
        scan(
            count,
            |i| {
                let word = chunk(text, i);
                // If the two windows cover the intervening bytes
                // and both are ASCII, folding preserves the width.
                if last <= 8 {
                    let tail = chunk(text, i + last);
                    if (word | tail) & splat(0x80) == 0 {
                        return zeros(((word ^ first) | (tail ^ end)) & !splat(0x20));
                    }
                }
                zeros((word ^ first) & !splat(0x20)) | (word & splat(0x80))
            },
            verify,
        )
    }

    #[inline]
    fn exact(&self, text: &[u8]) -> Option<Range<usize>> {
        let len = self.bytes.len();
        let last = text.len().checked_sub(len)?;
        if len == 1 {
            return scan(
                text.len(),
                |i| zeros(chunk(text, i) ^ self.first),
                |i| (text[i] == self.first as u8).then_some(i..i + 1),
            );
        }
        let mut i = 0;
        // Adjacent probes cover eight starts with only nine bytes,
        // even when fewer than eight full literals would fit.
        while let Some(block) = text[i..].first_chunk::<9>() {
            let diff = (chunk(block, 0) ^ self.first) | (chunk(block, 1) ^ self.second);
            // A zero byte borrows from its neighbor. This may also flag
            // a following 01 byte, but every candidate is verified below.
            let mut hits = diff.wrapping_sub(splat(1)) & !diff & splat(0x80);
            while hits != 0 {
                let pos = i + hits.trailing_zeros() as usize / 8;
                if text[pos..].starts_with(&self.bytes) {
                    return Some(pos..pos + len);
                }
                hits &= hits - 1;
            }
            i += 8;
            if i > last {
                return None;
            }
        }
        while i <= last {
            if text[i] == self.first as u8 && text[i..].starts_with(&self.bytes) {
                return Some(i..i + len);
            }
            i += 1;
        }
        None
    }
}

pub(super) fn splat(b: u8) -> u64 {
    u64::from_le_bytes([b; 8])
}

pub(super) fn chunk(text: &[u8], pos: usize) -> u64 {
    u64::from_le_bytes(text[pos..pos + 8].try_into().unwrap())
}

pub(super) fn zeros(diff: u64) -> u64 {
    // Clear the high bits before adding so lanes cannot carry.
    let low = splat(0x7f);
    !(((diff & low) + low) | diff | low)
}

pub(super) fn scan(
    count: usize,
    mask: impl Fn(usize) -> u64,
    verify: impl Fn(usize) -> Option<Range<usize>>,
) -> Option<Range<usize>> {
    if count < 8 {
        return (0..count).find_map(verify);
    }
    let mut i = 0;
    loop {
        let mut hits = mask(i);
        while hits != 0 {
            let pos = i + hits.trailing_zeros() as usize / 8;
            if let Some(hit) = verify(pos) {
                return Some(hit);
            }
            hits &= hits - 1;
        }
        if i == count - 8 {
            return None;
        }
        // Overlap the last word. Any earlier candidates in it already
        // failed verification, so the first success is still leftmost.
        i = (i + 8).min(count - 8);
    }
}
