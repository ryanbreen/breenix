//! One description of the bit trees for both directions. Dimensions,
//! initial values, transitions, and symbol partitions are from Pavlov,
//! LZMA specification (2015-06-14), "Range Decoder" through "Rep Match".
use super::*;
use io::Result;

pub const TOP: u32 = 1 << 24;
pub const TOTAL: u32 = 1 << 11;
const HALF: u16 = (TOTAL / 2) as u16;
pub const MAX_LEN: usize = 273;
pub const DEFAULT_PROP: u8 = 93; // xz(1) defaults lc=3, lp=0, pb=2

pub trait Bits {
    const UPDATE: bool = true;
    fn split(&mut self, prob: Option<u16>, emit: usize) -> Result<usize>;
    // The low four distance bits belong to the alignment tree.
    #[inline]
    fn direct(&mut self, width: usize, d: usize) -> Result<usize> {
        let mut value = 0;
        for i in (4..width).rev() {
            value |= self.split(None, (d >> i) & 1)? << i;
        }
        Ok(value)
    }
    // Keep the probability update with the range split in the bit loops.
    #[inline(always)]
    fn bit(&mut self, p: &mut u16, v: usize) -> Result<usize> {
        let b = self.split(Some(*p), v & 1)?;
        if Self::UPDATE {
            if b == 0 {
                *p += (TOTAL as u16 - *p) >> 5
            } else {
                *p -= *p >> 5
            }
        }
        Ok(b)
    }
    #[inline(always)]
    fn tree(&mut self, t: &mut [u16], width: usize, reverse: bool, v: usize) -> Result<usize> {
        let mut node = 1;
        let mut value = 0;
        for i in 0..width {
            let shift = if reverse { i } else { width - i - 1 };
            let bit = self.bit(&mut t[node], v >> shift)?;
            value |= bit << shift;
            node = node * 2 + bit;
        }
        Ok(value)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Token {
    Literal(u8),
    Match(usize, usize), // one-based distance and length
    Rep(usize, usize),   // index and length
    End,
}
impl Token {
    pub fn len(self) -> usize {
        match self {
            Self::Literal(_) => 1,
            Self::Match(_, n) | Self::Rep(_, n) => n,
            Self::End => 0,
        }
    }
}

#[derive(Clone, Copy)]
pub struct State {
    pub kind: usize,
    pub reps: [usize; 4],
}
impl Default for State {
    fn default() -> Self {
        Self {
            kind: 0,
            reps: [1; 4],
        }
    }
}
impl State {
    #[inline(always)]
    pub fn advance(&mut self, t: Token) {
        let s = self.kind;
        self.kind = match t {
            Token::Literal(_) => match s {
                0..=3 => 0,
                4..=9 => s - 3,
                _ => s - 6,
            },
            Token::Match(d, _) => {
                self.reps.rotate_right(1);
                self.reps[0] = d;
                if s < 7 {
                    7
                } else {
                    10
                }
            }
            Token::Rep(i, n) => {
                self.reps[..=i].rotate_right(1);
                if s >= 7 {
                    11
                } else if n == 1 {
                    9
                } else {
                    8
                }
            }
            Token::End => s,
        }
    }
}

pub(super) struct Length {
    pub(super) choice: [u16; 2],
    pub(super) small: [[[u16; 8]; 16]; 2],
    pub(super) high: [u16; 256],
}
impl Length {
    fn new() -> Self {
        Self {
            choice: [HALF; 2],
            small: [[[HALF; 8]; 16]; 2],
            high: [HALF; 256],
        }
    }
    fn code(&mut self, c: &mut impl Bits, p: usize, n: usize) -> Result<usize> {
        for i in 0..2 {
            if c.bit(&mut self.choice[i], usize::from(n >= 10 + 8 * i))? == 0 {
                return Ok(2 + i * 8 + c.tree(&mut self.small[i][p], 3, false, n - 2)?);
            }
        }
        Ok(18 + c.tree(&mut self.high, 8, false, n.saturating_sub(18))?)
    }
}

pub struct Model {
    pub(super) lc: usize,
    pub(super) lp_mask: usize,
    pub(super) pb_mask: usize,
    pub(super) lit: Vec<[u16; 768]>,
    pub(super) is_match: [[u16; 16]; 12],
    pub(super) rep: [[u16; 4]; 12],
    pub(super) long: [[u16; 16]; 12],
    pub(super) lengths: [Length; 2],
    pub(super) slots: [[u16; 64]; 4],
    pub(super) near: [[u16; 32]; 10],
    pub(super) align: [u16; 16],
}
impl Model {
    pub fn new(prop: u8, lzma2: bool) -> Result<Self> {
        let lc = prop as usize % 9;
        let lp = prop as usize / 9 % 5;
        let pb = prop as usize / 45;
        if pb > 4 || (lzma2 && lc + lp > 4) {
            return Err(error(UNSUPPORTED));
        }
        Ok(Self {
            lc,
            lp_mask: (1 << lp) - 1,
            pb_mask: (1 << pb) - 1,
            lit: vec![[HALF; 768]; 1 << (lc + lp)],
            is_match: [[HALF; 16]; 12],
            rep: [[HALF; 4]; 12],
            long: [[HALF; 16]; 12],
            lengths: [Length::new(), Length::new()],
            slots: [[HALF; 64]; 4],
            near: [[HALF; 32]; 10],
            align: [HALF; 16],
        })
    }
    pub(super) fn slot(d: usize) -> usize {
        if d < 4 {
            d
        } else {
            let log = d.ilog2() as usize;
            2 * log + ((d >> (log - 1)) & 1)
        }
    }
    #[inline]
    pub(super) fn slot_bits(
        &mut self,
        c: &mut impl Bits,
        group: usize,
        slot: usize,
    ) -> Result<usize> {
        c.tree(&mut self.slots[group], 6, false, slot)
    }
    #[inline]
    pub(super) fn distance_tail(
        &mut self,
        c: &mut impl Bits,
        slot: usize,
        d: usize,
    ) -> Result<usize> {
        if slot < 4 {
            return Ok(slot);
        }
        let width = slot / 2 - 1;
        let mut value = (2 + slot % 2) << width;
        if slot < 14 {
            value += c.tree(&mut self.near[slot - 4], width, true, d)?;
        } else {
            value |= c.direct(width, d)?;
            value |= c.tree(&mut self.align, 4, true, d)?;
        }
        Ok(value)
    }
    fn distance(&mut self, c: &mut impl Bits, n: usize, d: usize) -> Result<usize> {
        let slot = self.slot_bits(c, (n - 2).min(3), Self::slot(d))?;
        self.distance_tail(c, slot, d)
    }
    pub(super) fn match_prefix(&mut self, c: &mut impl Bits, s: usize, pos: usize) -> Result<()> {
        c.bit(&mut self.is_match[s][pos & self.pb_mask], 1)?;
        c.bit(&mut self.rep[s][0], 0)?;
        Ok(())
    }
    pub(super) fn length(
        &mut self,
        c: &mut impl Bits,
        pos: usize,
        rep: bool,
        n: usize,
    ) -> Result<usize> {
        self.lengths[rep as usize].code(c, pos & self.pb_mask, n)
    }
    // On decode, the range code supplies the decisions. On encode, 'emit'
    // supplies them. The two paths update exactly the same probabilities.
    #[inline(always)]
    pub fn token(
        &mut self,
        c: &mut impl Bits,
        state: State,
        pos: usize,
        prev: u8,
        predict: u8,
        emit: Token,
    ) -> Result<Token> {
        let p = pos & self.pb_mask;
        let s = state.kind;
        let literal = matches!(emit, Token::Literal(_));
        if c.bit(&mut self.is_match[s][p], usize::from(!literal))? == 0 {
            let ctx = ((pos & self.lp_mask) << self.lc) | (prev as usize >> (8 - self.lc));
            let table = &mut self.lit[ctx];
            let v = if let Token::Literal(b) = emit { b } else { 0 };
            // Only literals after a match use a predicted prefix.
            if s < 7 {
                return Ok(Token::Literal(
                    c.tree(&mut table[..256], 8, false, v as usize)? as u8,
                ));
            }
            let mut matched = true;
            let mut node = 1;
            for i in (0..8).rev() {
                let expected = (predict as usize >> i) & 1;
                let offset = if matched { (1 + expected) << 8 } else { 0 };
                let b = c.bit(&mut table[offset + node], v as usize >> i)?;
                matched &= b == expected;
                node = 2 * node + b;
            }
            return Ok(Token::Literal(node as u8));
        }
        let rep = &mut self.rep[s];
        let i = if let Token::Rep(i, _) = emit { i } else { 4 };
        if c.bit(&mut rep[0], usize::from(i != 4))? == 0 {
            let n = self.length(c, pos, false, emit.len().max(2))?;
            let d = if let Token::Match(d, _) = emit {
                d - 1
            } else {
                u32::MAX as usize
            };
            let distance = self.distance(c, n, d)?;
            return Ok(if distance == u32::MAX as usize {
                Token::End
            } else {
                Token::Match(distance + 1, n)
            });
        }
        let index = if c.bit(&mut rep[1], usize::from(i != 0))? == 0 {
            if c.bit(&mut self.long[s][p], usize::from(emit.len() != 1))? == 0 {
                return Ok(Token::Rep(0, 1));
            }
            0
        } else if c.bit(&mut rep[2], usize::from(i != 1))? == 0 {
            1
        } else {
            2 + c.bit(&mut rep[3], usize::from(i == 3))?
        };
        Ok(Token::Rep(
            index,
            self.length(c, pos, true, emit.len().max(2))?,
        ))
    }
}
