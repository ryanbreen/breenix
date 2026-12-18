//! A required ASCII prefix can only start on a unit boundary. Keep the
//! comparison bounded even for long literals with many near matches.
use super::{Inst, Prog, Unit};
use bu_bytes::ByteSlice;
use std::ops::Range;

pub(super) struct Prefix {
    bytes: Vec<u8>,
    pub(super) complete: bool,
}

impl Prefix {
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
        (!bytes.is_empty()).then_some(Self { bytes, complete })
    }

    pub(super) fn find(&self, text: &[u8], fold: bool) -> Option<Range<usize>> {
        let key = &self.bytes;
        let last = key.len() - 1;
        let count = text.len().checked_sub(last)?;
        let verify = |pos: usize| {
            let part = &text[pos..pos + key.len()];
            if !fold {
                return (part == key).then_some(pos..pos + key.len());
            }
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
        let splat = |b| u64::from_le_bytes([b; 8]);
        let first = splat(key[0]);
        let end = splat(key[last]);
        let chunk = |pos: usize| u64::from_le_bytes(text[pos..pos + 8].try_into().unwrap());
        let mut i = 0;
        while count - i >= 8 {
            let word = chunk(i);
            let diff = if fold {
                (word ^ first) & !splat(0x20)
            } else {
                (word ^ first) | (chunk(i + last) ^ end)
            };
            // Clear the high bits before adding so lanes cannot carry.
            let low = splat(0x7f);
            let mut hits = !(((diff & low) + low) | diff | low);
            if fold {
                hits |= word & !low;
            }
            while hits != 0 {
                let pos = i + hits.trailing_zeros() as usize / 8;
                if let Some(hit) = verify(pos) {
                    return Some(hit);
                }
                hits &= hits - 1;
            }
            i += 8;
        }
        (i..count).find_map(verify)
    }
}
