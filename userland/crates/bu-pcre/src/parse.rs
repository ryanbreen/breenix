use super::{
    class::{self, Part, Set},
    Atom, Branches,
    Error::Syntax,
    Flags, Piece, Regex, Result,
};
use bu_bytes::{ByteSlice, Unit};
use std::collections::HashMap;

struct Parser<'a> {
    rest: &'a [u8],
    flags: Flags,
    quoted: bool,
    depth: usize,
    assertions: usize,
    names: HashMap<&'a str, usize>,
    widths: Vec<Option<usize>>,
    highest_ref: usize,
}

pub fn compile(pattern: &[u8]) -> Result<Regex> {
    let mut p = Parser {
        rest: pattern,
        flags: Flags::default(),
        quoted: false,
        depth: 0,
        assertions: 0,
        names: HashMap::new(),
        widths: vec![None],
        highest_ref: 0,
    };
    let mut branches = p.branches()?;
    if !p.rest.is_empty() {
        return Err(Syntax("unmatched closing parenthesis"));
    }
    let groups = p.widths.len() - 1;
    if p.highest_ref > groups {
        return Err(Syntax("unknown capture"));
    }
    if p.highest_ref == 0 {
        assign_memo_ids(&mut branches, 0);
    }
    // Only skip starts that cannot reach the literal in ANY alternative.
    let required = required_literal(&branches[0]).and_then(|(c, fold, mut bound)| {
        for seq in &branches[1..] {
            let (other, other_fold, width) = required_literal(seq)?;
            if (c, fold) != (other, other_fold) {
                return None;
            }
            bound = bound.max(width);
        }
        Some((c, fold, bound))
    });
    Ok(Regex {
        branches,
        groups,
        required,
    })
}

fn required_literal(seq: &[Piece]) -> Option<(char, bool, usize)> {
    seq.iter().enumerate().skip(1).rev().find_map(|(i, piece)| {
        let Atom::Char(set) = &piece.atom else {
            return None;
        };
        match set.parts.as_slice() {
            [Part::Literal(c)] if piece.min > 0 && !set.inverted => {
                Some((*c, set.fold, max_bytes(&seq[..i])))
            }
            _ => None,
        }
    })
}

// Saturation, unbounded repeats and unknown capture lengths all disable
// the distance skip. A scalar or CRLF consumes at most four UTF-8 bytes.
fn max_bytes(seq: &[Piece]) -> usize {
    seq.iter().fold(0usize, |sum, p| {
        let width = match &p.atom {
            Atom::Char(_) | Atom::Newline => 4,
            Atom::Invalid(_) => 1,
            Atom::Anchor(..) | Atom::Reset | Atom::Look { .. } => 0,
            Atom::Ref(..) => usize::MAX,
            Atom::Group(b, _) | Atom::Atomic(b) => {
                b.iter().map(|s| max_bytes(s)).max().unwrap_or(0)
            }
        };
        sum.saturating_add(width.saturating_mul(p.max))
    })
}

// A group executed once preserves the fixed continuation of its loops.
// Inside a repeated group the enclosing count can change at the same offset.
fn assign_memo_ids(branches: &mut Branches, mut next: usize) -> usize {
    for piece in branches.iter_mut().flatten() {
        if piece.max == usize::MAX {
            piece.memo = Some(next);
            next += 1;
        } else if piece.min == 1 && piece.max == 1 {
            if let Atom::Group(inner, _) = &mut piece.atom {
                next = assign_memo_ids(inner, next);
            }
        }
    }
    next
}

impl Piece {
    fn once(atom: Atom) -> Self {
        Self {
            atom,
            min: 1,
            max: 1,
            lazy: false,
            memo: None,
        }
    }
}
fn syntax(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| Syntax("invalid character in pattern syntax"))
}
impl<'a> Parser<'a> {
    fn eat(&mut self, s: &str) -> bool {
        if let Some(t) = self.rest.strip_prefix(s.as_bytes()) {
            self.rest = t;
            true
        } else {
            false
        }
    }
    fn invalid(&mut self) -> Option<Atom> {
        if let Some(Unit::Invalid(b)) = self.rest.units().next() {
            self.rest = &self.rest[1..];
            Some(Atom::Invalid(b))
        } else {
            None
        }
    }
    fn bump(&mut self) -> Result<char> {
        let c = self
            .rest
            .units()
            .next()
            .ok_or(Syntax("unexpected end of pattern"))?
            .scalar()
            .ok_or(Syntax("expected a character"))?;
        self.rest = &self.rest[c.len_utf8()..];
        Ok(c)
    }
    fn until(&mut self, end: char) -> Result<&'a str> {
        let i = self
            .rest
            .iter()
            .position(|&b| b == end as u8)
            .ok_or(Syntax("missing delimiter"))?;
        let s = syntax(&self.rest[..i])?;
        self.rest = &self.rest[i + 1..];
        Ok(s)
    }
    // Quoting changes tokenization, so a following quantifier still binds
    // just the last quoted character. Extended mode never strips class text.
    fn skip(&mut self, in_class: bool) {
        loop {
            if self.eat("\\E") {
                self.quoted = false
            } else if self.quoted {
                break;
            } else if self.eat("\\Q") {
                self.quoted = true
            } else if !in_class && self.flags.x {
                while self
                    .rest
                    .first()
                    .is_some_and(|b| b.is_ascii_whitespace() || *b == 0x0b)
                {
                    self.rest = &self.rest[1..];
                }
                if self.eat("#") {
                    self.rest = self
                        .rest
                        .splitn(2, |&b| b == b'\n')
                        .nth(1)
                        .unwrap_or_default()
                } else if !self.rest.starts_with(b"\\Q") && !self.rest.starts_with(b"\\E") {
                    break;
                }
            } else {
                break;
            }
        }
    }

    fn branches(&mut self) -> Result<Branches> {
        let mut branches = vec![];
        loop {
            let mut seq = vec![];
            loop {
                self.skip(false);
                if self.rest.is_empty()
                    || !self.quoted && matches!(self.rest.first(), Some(b')' | b'|'))
                {
                    break;
                }
                let atom = if let Some(a) = self.invalid() {
                    a
                } else if self.quoted {
                    let c = self.bump()?;
                    self.single(Part::Literal(c))
                } else {
                    if self.bounds()?.is_some() {
                        return Err(Syntax("nothing to repeat"));
                    }
                    match self.bump()? {
                        '(' => {
                            let Some(a) = self.group()? else { continue };
                            a
                        }
                        '[' => self.class()?,
                        '\\' => self.escape()?,
                        '.' => self.single(Part::Kind(if self.flags.s { '.' } else { 'n' })),
                        c @ ('^' | '$') => Atom::Anchor(c, self.flags.m),
                        c => self.single(Part::Literal(c)),
                    }
                };
                let mut piece = Piece::once(atom);
                self.skip(false);
                if !self.quoted {
                    if let Some((min, max)) = self.bounds()? {
                        if matches!(piece.atom, Atom::Reset | Atom::Anchor(..)) {
                            return Err(Syntax("invalid repetition"));
                        }
                        piece.min = min;
                        piece.max = max;
                        self.skip(false);
                        if !self.quoted && self.eat("?") {
                            piece.lazy = true
                        } else if !self.quoted && self.eat("+") {
                            piece = Piece::once(Atom::Atomic(vec![vec![piece]]));
                        }
                    }
                }
                seq.push(piece);
            }
            branches.push(seq);
            if !self.eat("|") {
                return Ok(branches);
            }
        }
    }
    fn bounds(&mut self) -> Result<Option<(usize, usize)>> {
        if self.eat("*") {
            return Ok(Some((0, usize::MAX)));
        }
        if self.eat("+") {
            return Ok(Some((1, usize::MAX)));
        }
        if self.eat("?") {
            return Ok(Some((0, 1)));
        }
        let Some(body) = self.rest.strip_prefix(b"{") else {
            return Ok(None);
        };
        let len = body
            .iter()
            .copied()
            .take_while(|b| matches!(b, b'0'..=b'9' | b' ' | b'\t' | b','))
            .count();
        let Some(tail) = body[len..].strip_prefix(b"}") else {
            return Ok(None);
        };
        let spec = syntax(&body[..len])?;
        let (a, b) = spec.split_once(',').unwrap_or((spec, spec));
        let (a, b) = (a.trim(), b.trim());
        if a.is_empty() && b.is_empty()
            || ![a, b].iter().all(|s| s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Ok(None);
        }
        let count = |s: &str| {
            s.parse::<u16>()
                .map(usize::from)
                .map_err(|_| Syntax("repeat count too large"))
        };
        let min = if a.is_empty() { 0 } else { count(a)? };
        let max = if b.is_empty() { usize::MAX } else { count(b)? };
        if min > max {
            return Err(Syntax("reversed repetition bounds"));
        }
        self.rest = tail;
        Ok(Some((min, max)))
    }

    fn group(&mut self) -> Result<Option<Atom>> {
        if self.depth >= 64 {
            return Err(Syntax("pattern nested too deeply"));
        }
        let outer = self.flags;
        let mut look = None;
        let mut atomic = false;
        let mut capture = true;
        let mut name = None;
        if self.eat("?") {
            capture = false;
            if self.eat("P=") {
                let s = self.until(')')?;
                return self.reference(s).map(Some);
            } else if self.eat(">") {
                atomic = true
            } else if self.eat("=") {
                look = Some((true, false))
            } else if self.eat("!") {
                look = Some((false, false))
            } else if self.eat("<=") {
                look = Some((true, true))
            } else if self.eat("<!") {
                look = Some((false, true))
            } else if self.eat("P<") || self.eat("<") {
                name = Some(self.until('>')?)
            } else if self.eat("'") {
                name = Some(self.until('\'')?)
            } else if !self.eat(":") {
                let mut on = true;
                loop {
                    match self.bump()? {
                        'i' => self.flags.i = on,
                        'm' => self.flags.m = on,
                        's' => self.flags.s = on,
                        'x' => self.flags.x = on,
                        '-' if on => on = false,
                        ')' => return Ok(None),
                        ':' => break,
                        _ => return Err(Syntax("unknown group or option")),
                    }
                }
            }
        }
        let id = if capture || name.is_some() {
            let id = self.widths.len();
            if let Some(s) = name {
                if s.is_empty()
                    || s.starts_with(|c: char| c.is_ascii_digit())
                    || !s.chars().all(class::word)
                    || self.names.insert(s, id).is_some()
                {
                    return Err(Syntax("invalid or duplicate group name"));
                }
            }
            self.widths.push(None);
            Some(id)
        } else {
            None
        };
        self.assertions += usize::from(look.is_some());
        self.depth += 1;
        let branches = self.branches()?;
        self.depth -= 1;
        self.assertions -= usize::from(look.is_some());
        if !self.eat(")") {
            return Err(Syntax("unterminated group"));
        }
        self.flags = outer;
        if let Some(id) = id {
            self.widths[id] = self.common(&branches)
        }
        Ok(Some(if let Some((positive, back)) = look {
            let behind = if back {
                Some(
                    branches
                        .iter()
                        .map(|b| {
                            self.width(b)
                                .filter(|&n| n <= 65535)
                                .ok_or(Syntax("lookbehind requires fixed length"))
                        })
                        .collect::<Result<_>>()?,
                )
            } else {
                None
            };
            Atom::Look {
                positive,
                branches,
                behind,
            }
        } else if atomic {
            Atom::Atomic(branches)
        } else {
            Atom::Group(branches, id)
        }))
    }
    fn common(&self, branches: &Branches) -> Option<usize> {
        let n = self.width(&branches[0])?;
        branches[1..]
            .iter()
            .all(|b| self.width(b) == Some(n))
            .then_some(n)
    }
    fn width(&self, seq: &[Piece]) -> Option<usize> {
        seq.iter().try_fold(0usize, |sum, p| {
            if p.max == 0 {
                return Some(sum);
            }
            let n = match &p.atom {
                Atom::Char(_) | Atom::Invalid(_) => 1,
                Atom::Group(b, _) | Atom::Atomic(b) => self.common(b)?,
                Atom::Newline => return None,
                Atom::Ref(id, _) => self.widths.get(*id).copied().flatten()?,
                _ => 0,
            };
            if n != 0 && p.min != p.max {
                return None;
            }
            sum.checked_add(n.checked_mul(p.min)?)
        })
    }

    fn reference(&mut self, s: &str) -> Result<Atom> {
        let id = if let Some(num) = s.strip_prefix('-') {
            num.parse::<usize>()
                .ok()
                .and_then(|n| self.widths.len().checked_sub(n))
        } else {
            s.parse().ok().or_else(|| self.names.get(s).copied())
        };
        let id = id.filter(|&n| n > 0).ok_or(Syntax("unknown capture"))?;
        self.highest_ref = self.highest_ref.max(id);
        Ok(Atom::Ref(id, self.flags.i))
    }
    fn escape(&mut self) -> Result<Atom> {
        if let Some(a) = self.invalid() {
            return Ok(a);
        }
        let start = self.rest;
        let c = self.bump()?;
        match c {
            'A' | 'G' | 'Z' | 'z' | 'b' | 'B' => Ok(Atom::Anchor(c, false)),
            'K' if self.assertions == 0 => Ok(Atom::Reset),
            'R' => Ok(Atom::Newline),
            'N' => Ok(self.single(Part::Kind('n'))),
            '1'..='9' => {
                while self.rest.first().is_some_and(u8::is_ascii_digit) {
                    self.rest = &self.rest[1..];
                }
                self.reference(syntax(&start[..start.len() - self.rest.len()])?)
            }
            'k' | 'g' => {
                let s = match self.bump()? {
                    '{' => self.until('}')?.trim(),
                    '<' if c == 'k' => self.until('>')?,
                    '\'' if c == 'k' => self.until('\'')?,
                    '0'..='9' | '-' if c == 'g' => {
                        while self.rest.first().is_some_and(u8::is_ascii_digit) {
                            self.rest = &self.rest[1..];
                        }
                        syntax(&start[1..start.len() - self.rest.len()])?
                    }
                    _ => return Err(Syntax("invalid backreference")),
                };
                self.reference(s)
            }
            _ => {
                let part = self.escaped_part(c)?;
                Ok(self.single(part))
            }
        }
    }
    fn single(&self, part: Part) -> Atom {
        Atom::Char(Set {
            parts: vec![part],
            fold: self.flags.i,
            inverted: false,
        })
    }
    fn escaped_part(&mut self, c: char) -> Result<Part> {
        let literal = match c {
            'w' | 'W' | 'd' | 'D' | 'h' | 'H' | 's' | 'S' | 'v' | 'V' => return Ok(Part::Kind(c)),
            'a' => '\x07',
            'b' => '\x08',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            'f' => '\x0c',
            'e' => '\x1b',
            'x' | 'o' | '0' => {
                let radix = if c == 'x' { 16 } else { 8 };
                let digits = if c != '0' && self.eat("{") {
                    self.until('}')?.trim()
                } else if c == 'o' {
                    return Err(Syntax("expected octal braces"));
                } else {
                    let len = self
                        .rest
                        .iter()
                        .map(|&b| b as char)
                        .take(2)
                        .take_while(|c| c.is_digit(radix))
                        .count();
                    let (digits, t) = self.rest.split_at(len);
                    self.rest = t;
                    if len == 0 {
                        "0"
                    } else {
                        syntax(digits)?
                    }
                };
                u32::from_str_radix(digits, radix)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or(Syntax("invalid code point"))?
            }
            c if !c.is_ascii_alphanumeric() => c,
            _ => return Err(Syntax("unsupported escape")),
        };
        Ok(Part::Literal(literal))
    }
    fn part(&mut self) -> Result<Part> {
        if !self.quoted {
            if self.eat("\\") {
                let c = self.bump()?;
                return self.escaped_part(c);
            }
            if self.eat("[:") {
                let neg = self.eat("^");
                let i = self
                    .rest
                    .windows(2)
                    .position(|w| w == b":]")
                    .ok_or(Syntax("unterminated character class"))?;
                let s = syntax(&self.rest[..i])?;
                let t = &self.rest[i + 2..];
                class::posix(s, 'a', false).ok_or(Syntax("unknown character class"))?;
                self.rest = t;
                return Ok(Part::Posix(s.to_owned(), neg));
            }
        }
        self.bump().map(Part::Literal)
    }
    fn class(&mut self) -> Result<Atom> {
        let inverted = self.eat("^");
        let mut parts = vec![];
        loop {
            self.skip(true);
            if !self.quoted && !parts.is_empty() && self.eat("]") {
                break;
            }
            let first = self.part()?;
            self.skip(true);
            if !self.quoted && !self.rest.starts_with(b"-]") && self.eat("-") {
                self.skip(true);
                match (first, self.part()?) {
                    (Part::Literal(a), Part::Literal(b)) if a <= b => parts.push(Part::Range(a, b)),
                    _ => return Err(Syntax("invalid class range")),
                }
            } else {
                parts.push(first)
            }
        }
        Ok(Atom::Char(Set {
            parts,
            inverted,
            fold: self.flags.i,
        }))
    }
}
