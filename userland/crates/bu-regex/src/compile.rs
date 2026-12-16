//! Adapted from libs/libbreenix-libc/src/regex/compile.rs. Each atom
//! occupies a contiguous Thompson program fragment. Inserting a branch
//! relocates local jumps, so bounded repeats can copy the whole fragment.
use super::{Error, Options};
use bu_bytes::{ByteSlice, Unit};
use bu_locale::Class;
type Result<T> = std::result::Result<T, Error>;

/// What an assertion requires of the position it is tested at.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Assert {
    LineStart,
    LineEnd,
    WordBoundary,
    NotWordBoundary,
    WordStart,
    WordEnd,
    TextStart,
    TextEnd,
    AfterNonWord,
    BeforeNonWord,
}

#[derive(Clone, Copy)]
pub(crate) enum Inst {
    Rune(Unit),
    Bracket(u32),
    Word(bool),
    Space(bool),
    Any,
    AnyButNewline,
    /// Try the first target, then the second.
    Split(u32, u32),
    Jmp(u32),
    Save(u32),
    Mark(u32),
    Clear(u32, u32),
    Assert(Assert),
    Backref(u32),
    Match,
}

pub(crate) struct Prog {
    pub(crate) insts: Vec<Inst>,
    pub(crate) brackets: Vec<Bracket>,
    pub(crate) backrefs: bool,
    pub(crate) fragments: bool,
    pub(crate) minimal: u32,
    pub(crate) nsub: usize,
    pub(crate) word_edges: super::WordEdges,
    pub(crate) latin1_icase: bool,
    pub(crate) icase: bool,
    pub(crate) newline: bool,
}

pub(crate) struct Bracket {
    pub negate: bool,
    pub items: Vec<Item>,
}

pub(crate) enum Item {
    Invalid(u8),
    Scalar(char),
    Range(char, char),
    Class(Class),
    Equivalent(char),
}

impl Item {
    // A malformed member has no matching scalar, but its byte value
    // still supplies a numeric endpoint in a GNU sed range.
    fn endpoint(self) -> Result<char> {
        match self {
            Self::Scalar(c) => Ok(c),
            Self::Invalid(b) => Ok(char::from(b)),
            _ => Err(Error::Range),
        }
    }
}

fn class(name: &[u8]) -> Result<Class> {
    use Class::*;
    Ok(match name {
        b"alnum" => Alnum,
        b"alpha" => Alpha,
        b"blank" => Blank,
        b"cntrl" => Cntrl,
        b"digit" => Digit,
        b"graph" => Graph,
        b"lower" => Lower,
        b"print" => Print,
        b"punct" => Punct,
        b"space" => Space,
        b"upper" => Upper,
        b"xdigit" => Xdigit,
        _ => return Err(Error::Class),
    })
}

const PENDING: u32 = u32::MAX;
const DUP_MAX: u32 = 32767;
const MAX_INSTS: usize = 1 << 18;

#[test]
fn ere_braces_require_a_complete_interval() {
    for pattern in ["a{1", "a{1,", "a{1,x}", "foo{1 bar", "a{99999x"] {
        let re = crate::Regex::new(pattern, Options::default()).unwrap();
        assert_eq!(
            re.find(&format!("x{pattern}")),
            Ok(Some(1..1 + pattern.len()))
        );
    }
    for pattern in ["a{2,1}", "a{32768}"] {
        assert!(matches!(
            parse(pattern.as_bytes(), Options::default(), false),
            Err(Error::Bounds)
        ));
    }
}

pub(super) fn targets(inst: &mut Inst, f: impl Fn(u32) -> u32) {
    match inst {
        Inst::Split(a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Inst::Jmp(a) => *a = f(*a),
        _ => {}
    }
}

struct Parser<'a> {
    p: &'a [u8],
    i: usize,
    ere: bool,
    sed: bool,
    separator: bool,
    prog: Prog,
    /// Groups opened so far, and which of them are closed (for back-references).
    groups: u32,
    closed: Vec<bool>,
    depth: u32,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.p.get(self.i).copied()
    }

    fn peek2(&self) -> Option<u8> {
        self.p.get(self.i + 1).copied()
    }

    fn len(&self) -> u32 {
        self.prog.insts.len() as u32
    }

    fn emit(&mut self, inst: Inst) -> Result<()> {
        if self.prog.insts.len() >= MAX_INSTS {
            return Err(Error::Limit);
        }
        self.prog.insts.push(inst);
        Ok(())
    }

    /// Insert `inst` at `at`. Targets past `at` move up by one; a target equal to `at` moves
    /// only when its instruction moved too, so code before `at` that jumps to `at` now
    /// reaches the inserted instruction.
    fn insert(&mut self, at: u32, inst: Inst) -> Result<()> {
        if self.prog.insts.len() >= MAX_INSTS {
            return Err(Error::Limit);
        }
        // Earlier code can only target the beginning of this atom.
        for ins in &mut self.prog.insts[at as usize..] {
            targets(ins, |t| if t != PENDING && t >= at { t + 1 } else { t });
        }
        self.prog.insts.insert(at as usize, inst);
        Ok(())
    }

    fn set_inst(&mut self, at: u32, inst: Inst) {
        self.prog.insts[at as usize] = inst;
    }

    fn scalar(&self, at: usize) -> Result<char> {
        self.p[at..]
            .units()
            .next()
            .and_then(Unit::scalar)
            .ok_or(Error::Bracket)
    }
    fn literal(&mut self, c: u8) -> Result<()> {
        let u = if c.is_ascii() {
            Unit::Scalar(c as char)
        } else {
            self.p[self.i - 1..].units().next().ok_or(Error::Pattern)?
        };
        self.i += u.width() - 1;
        self.emit(Inst::Rune(u))
    }
    /// Is the parser at an alternation operator?
    fn at_alt(&self) -> bool {
        if self.ere {
            self.peek() == Some(b'|')
        } else {
            self.peek() == Some(b'\\') && self.peek2() == Some(b'|')
        }
    }

    /// Is the parser at the end of a group?
    fn at_close(&self) -> bool {
        if self.ere {
            self.depth > 0 && self.peek() == Some(b')')
        } else {
            self.peek() == Some(b'\\') && self.peek2() == Some(b')')
        }
    }

    fn alternation(&mut self) -> Result<()> {
        let mut start = self.len();
        let mut jumps: Vec<u32> = Vec::new();
        self.branch()?;
        while self.at_alt() {
            self.i += if self.ere { 1 } else { 2 };
            self.insert(start, Inst::Split(start + 1, PENDING))?;
            self.emit(Inst::Jmp(PENDING))?;
            jumps.push(self.len() - 1);
            let next = self.len();
            self.set_inst(start, Inst::Split(start + 1, next));
            start = next;
            self.branch()?;
        }
        let end = self.len();
        for &j in jumps.as_slice() {
            self.set_inst(j, Inst::Jmp(end));
        }
        Ok(())
    }

    fn branch(&mut self) -> Result<()> {
        let mut first = true;
        while self.peek().is_some() && !self.at_alt() && !self.at_close() {
            self.piece(first)?;
            first = false;
        }
        Ok(())
    }

    fn piece(&mut self, first: bool) -> Result<()> {
        let start = self.len();
        let quantifiable = self.atom(first)?;
        if self.separator && !quantifiable {
            // After a tac assertion, parse the next symbol as its own atom.
            return Ok(());
        }
        loop {
            let c = self.peek();
            let (min, max) = if c == Some(b'*') {
                self.i += 1;
                (0, None)
            } else if (self.ere || self.separator) && c == Some(b'+') {
                self.i += 1;
                (1, None)
            } else if (self.ere || self.separator) && c == Some(b'?') {
                self.i += 1;
                (0, Some(1))
            } else if self.ere && c == Some(b'{') && (self.sed || self.ere_interval()) {
                self.i += 1;
                self.interval()?
            } else if !self.ere && !self.separator && c == Some(b'\\') && self.peek2() == Some(b'{')
            {
                self.i += 2;
                self.interval()?
            } else if !self.ere && !self.separator && c == Some(b'\\') && self.peek2() == Some(b'+')
            {
                self.i += 2;
                (1, None)
            } else if !self.ere && !self.separator && c == Some(b'\\') && self.peek2() == Some(b'?')
            {
                self.i += 2;
                (0, Some(1))
            } else {
                return Ok(());
            };
            if !quantifiable {
                return Err(Error::Repetition);
            }
            self.repeat(start, min, max)?;
            // GNU parses *?, +? and ?? as stacked quantifiers. Keep
            // the existing minimal policy for interval suffixes.
            if self.ere && c == Some(b'{') && self.peek() == Some(b'?') {
                self.i += 1;
                let tag = 2 * self.prog.minimal;
                self.prog.minimal += 1;
                self.insert(start, Inst::Mark(tag))?;
                self.emit(Inst::Mark(tag + 1))?;
            }
        }
    }

    // GNU grep treats an incomplete ERE interval as literal text. Check
    // syntax before converting numbers so only complete forms can overflow.
    fn ere_interval(&self) -> bool {
        let mut bytes = self.p[self.i + 1..].iter().copied().peekable();
        let mut lower = false;
        while bytes.next_if(u8::is_ascii_digit).is_some() {
            lower = true
        }
        if bytes.next_if_eq(&b',').is_some() {
            while bytes.next_if(u8::is_ascii_digit).is_some() {}
        } else if !lower {
            return false;
        }
        bytes.next() == Some(b'}')
    }

    /// `{m}`, `{m,}`, `{m,n}` (or `\{...\}`), after the opening brace.
    fn interval(&mut self) -> Result<(u32, Option<u32>)> {
        let number = |s: &mut Self| -> Result<Option<u32>> {
            let mut v: Option<u32> = None;
            while let Some(d) = s.peek().filter(|d| d.is_ascii_digit()) {
                let n = v.unwrap_or(0) * 10 + (d - b'0') as u32;
                if n > DUP_MAX {
                    return Err(Error::Bounds);
                }
                v = Some(n);
                s.i += 1;
            }
            Ok(v)
        };
        let lo = number(self)?;
        let hi = if self.peek() == Some(b',') {
            self.i += 1;
            number(self)?
        } else {
            Some(lo.ok_or(Error::Bounds)?)
        };
        let closed = if self.ere {
            self.peek() == Some(b'}')
        } else {
            self.peek() == Some(b'\\') && self.peek2() == Some(b'}')
        };
        if !closed {
            return Err(if self.peek().is_none() {
                Error::Brace
            } else {
                Error::Bounds
            });
        }
        self.i += if self.ere { 1 } else { 2 };
        let lo = lo.unwrap_or(0);
        if hi.is_some_and(|h| h < lo) {
            return Err(Error::Bounds);
        }
        Ok((lo, hi))
    }

    /// Copy the code in [s, e) to the end of the program.
    fn copy(&mut self, s: u32, e: u32) -> Result<()> {
        let base = self.len();
        for k in s..e {
            let mut inst = self.prog.insts[k as usize];
            targets(&mut inst, |t| {
                if t != PENDING && t >= s && t <= e {
                    t - s + base
                } else {
                    t
                }
            });
            self.emit(inst)?;
        }
        Ok(())
    }

    fn star(&mut self, s: u32) -> Result<()> {
        self.insert(s, Inst::Split(s + 1, PENDING))?;
        self.emit(Inst::Jmp(s))?;
        let end = self.len();
        self.set_inst(s, Inst::Split(s + 1, end));
        Ok(())
    }

    fn optional(&mut self, s: u32) -> Result<()> {
        self.insert(s, Inst::Split(s + 1, PENDING))?;
        let end = self.len();
        self.set_inst(s, Inst::Split(s + 1, end));
        Ok(())
    }

    /// Apply {min,max} to the code in [s, end).
    fn repeat(&mut self, s: u32, min: u32, max: Option<u32>) -> Result<()> {
        let e = self.len();
        if max == Some(0) {
            self.prog.insts.truncate(s as usize);
            return Ok(());
        }
        if min == 0 {
            match max {
                None => return self.star(s),
                Some(n) => {
                    // The first copy, then n-1 more, each optional.
                    let len = e - s;
                    for _ in 1..n {
                        let at = self.len();
                        self.copy(s, s + len)?;
                        self.optional(at)?;
                    }
                    return self.optional(s);
                }
            }
        }
        let len = e - s;
        for _ in 1..min {
            self.copy(s, s + len)?;
        }
        match max {
            None => {
                let at = self.len();
                self.copy(s, s + len)?;
                self.star(at)
            }
            Some(n) => {
                for _ in min..n {
                    let at = self.len();
                    self.copy(s, s + len)?;
                    self.optional(at)?;
                }
                Ok(())
            }
        }
    }

    /// Emit one atom; false when it is an assertion, which takes no quantifier.
    fn atom(&mut self, first: bool) -> Result<bool> {
        let c = self.peek().ok_or(Error::Pattern)?;
        self.i += 1;
        match c {
            b'(' if self.ere => self.group(),
            b'.' => {
                // tac excludes newline from dot alone, unlike REG_NEWLINE.
                let inst = if self.separator || self.prog.newline {
                    Inst::AnyButNewline
                } else {
                    Inst::Any
                };
                self.emit(inst)?;
                Ok(true)
            }
            b'[' => {
                self.bracket()?;
                Ok(true)
            }
            b'^' if self.ere || first => {
                self.emit(Inst::Assert(Assert::LineStart))?;
                if !self.ere && !self.separator && self.peek() == Some(b'*') {
                    // `^*` in basic syntax: the star is an ordinary character.
                    self.i += 1;
                    self.literal(b'*')?;
                }
                Ok(false)
            }
            b'$' if self.ere || self.peek().is_none() || self.at_alt() || self.at_close() => {
                self.emit(Inst::Assert(Assert::LineEnd))?;
                Ok(false)
            }
            b'*' if first => {
                self.literal(b'*')?;
                Ok(true)
            }
            b'{' if self.ere && self.sed => Err(Error::Repetition),
            b'+' | b'?' | b'{' if self.ere && first => {
                self.literal(c)?;
                Ok(true)
            }
            b'*' | b'+' | b'?' if self.ere => Err(Error::Repetition),
            b'\\' => self.escape(first),
            _ => {
                self.literal(c)?;
                Ok(true)
            }
        }
    }

    fn group(&mut self) -> Result<bool> {
        self.groups += 1;
        let n = self.groups;
        if self.depth >= 128 {
            return Err(Error::Limit);
        }
        self.closed.push(false);
        let clear = self.len();
        self.emit(Inst::Clear(n, n + 1))?;
        self.emit(Inst::Save(2 * n))?;
        self.depth += 1;
        self.alternation()?;
        self.depth -= 1;
        let closed = if self.ere {
            self.peek() == Some(b')')
        } else {
            self.peek() == Some(b'\\') && self.peek2() == Some(b')')
        };
        if !closed {
            return Err(Error::Parenthesis);
        }
        self.i += if self.ere { 1 } else { 2 };
        self.set_inst(clear, Inst::Clear(n, self.groups + 1));
        self.emit(Inst::Save(2 * n + 1))?;
        self.closed[(n - 1) as usize] = true;
        Ok(true)
    }

    fn escape(&mut self, first: bool) -> Result<bool> {
        let c = self.peek().ok_or(Error::Escape)?;
        self.i += 1;
        let assert = |s: &mut Self, a: Assert| -> Result<bool> {
            s.emit(Inst::Assert(a))?;
            Ok(false)
        };
        match c {
            b'(' if !self.ere => self.group(),
            b')' if !self.ere => Err(Error::Parenthesis),
            b'{' if !self.ere && !self.separator => {
                if first {
                    self.literal(b'{')?;
                    Ok(true)
                } else {
                    Err(Error::Repetition)
                }
            }
            b'1'..=b'9' => {
                let n = (c - b'0') as u32;
                if n > self.groups || !self.closed[(n - 1) as usize] {
                    return Err(Error::Reference);
                }

                self.emit(Inst::Backref(n))?;
                Ok(true)
            }
            b'w' | b'W' | b's' | b'S' => {
                let negate = c.is_ascii_uppercase();
                self.emit(if c.eq_ignore_ascii_case(&b'w') {
                    Inst::Word(negate)
                } else {
                    Inst::Space(negate)
                })?;
                Ok(true)
            }
            b'b' => assert(self, Assert::WordBoundary),
            b'B' => assert(self, Assert::NotWordBoundary),
            b'<' => assert(self, Assert::WordStart),
            b'>' => assert(self, Assert::WordEnd),
            b'`' => assert(self, Assert::TextStart),
            b'\'' => assert(self, Assert::TextEnd),
            _ => {
                self.literal(c)?;
                Ok(true)
            }
        }
    }

    fn item(&mut self) -> Result<Item> {
        if !self.separator && self.peek() == Some(b'[') {
            if let Some(kind @ (b'.' | b'=' | b':')) = self.peek2() {
                let body = self.i + 2;
                let close = self.p[body..]
                    .windows(2)
                    .position(|w| w == [kind, b']'])
                    .ok_or(Error::Bracket)?
                    + body;
                self.i = close + 2;
                if kind == b':' {
                    return class(&self.p[body..close]).map(Item::Class);
                }
                let c = self.scalar(body)?;
                if close != body + c.len_utf8() {
                    return Err(Error::Collation);
                }
                // This locale has one scalar per collating element.
                return Ok(if kind == b'=' {
                    Item::Equivalent(c)
                } else {
                    Item::Scalar(c)
                });
            }
        }
        let unit = self.p[self.i..].units().next().ok_or(Error::Bracket)?;
        self.i += unit.width();
        Ok(match unit {
            Unit::Scalar(c) => Item::Scalar(c),
            Unit::Invalid(b) => Item::Invalid(b),
        })
    }

    fn bracket(&mut self) -> Result<()> {
        let negate = self.peek() == Some(b'^');
        if negate {
            self.i += 1;
        }
        let mut items = Vec::new();
        loop {
            let c = self.peek().ok_or(Error::Bracket)?;
            if c == b']' && !items.is_empty() {
                self.i += 1;
                break;
            }
            if c == b'-' && !items.is_empty() && self.peek2() != Some(b']') {
                return Err(Error::Range);
            }
            let mut item = self.item()?;
            if self.peek() == Some(b'-') && self.peek2().is_some_and(|d| d != b']') {
                self.i += 1;
                let lo = item.endpoint()?;
                let hi = self.item()?.endpoint()?;
                if !self.separator
                    && bu_locale::collate(lo.encode_utf8(&mut [0; 4]), hi.encode_utf8(&mut [0; 4]))
                        .is_gt()
                {
                    return Err(Error::Range);
                }
                item = Item::Range(lo, hi);
            }
            items.push(item);
        }
        let index = self.prog.brackets.len() as u32;
        self.prog.brackets.push(Bracket { negate, items });
        self.emit(Inst::Bracket(index))
    }
}

pub(super) fn parse(pattern: &[u8], options: Options, separator: bool) -> Result<Prog> {
    let mut parser = Parser {
        p: pattern,
        i: 0,
        ere: options.extended,
        sed: options.sed,
        separator,
        prog: Prog {
            insts: Vec::new(),
            brackets: Vec::new(),
            backrefs: false,
            fragments: false,
            minimal: 0,
            nsub: 0,
            icase: options.icase,
            word_edges: options.word_edges,
            latin1_icase: options.latin1_icase,
            newline: options.newline,
        },
        groups: 0,
        closed: Vec::new(),
        depth: 0,
    };
    parser.emit(Inst::Save(0))?;
    parser.alternation()?;
    if parser.peek().is_some() {
        // Only an unmatched close of a group stops the top level.
        return Err(Error::Parenthesis);
    }
    parser.emit(Inst::Save(1))?;
    parser.emit(Inst::Match)?;
    // Count only live references after interval expansion and deletion.
    parser.prog.backrefs = parser
        .prog
        .insts
        .iter()
        .any(|i| matches!(i, Inst::Backref(_)));
    parser.prog.nsub = parser.groups as usize;
    Ok(parser.prog)
}
